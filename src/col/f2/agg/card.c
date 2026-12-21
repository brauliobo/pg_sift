/*
 * col/f2/agg/card.c - planner statistics folded from a stratified sample of the parts in a plan snapshot.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "port/atomics.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/memutils.h"

#include "agg/stats.h"
#include "col/am.h"
#include "col/am/int.h"
#include "col/api/rel.h"
#include "core/shm/dsmreg.h"
#include "core/cachebudget.h"
#include "core/memtrack.h"
#include "col/f2/stats.h"
#include "col/f2/agg/card_mstats.h"
#include "col/f2/f2.h"
#include "col/f2/cache.h"
#include "col/f2/scope/scope.h"
#include "col/f2/agg/bridge.h"
#include "col/f2/store/store.h"
#include "col/granule/granule.h"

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

typedef struct CardPart
{
	int			pi;
	const SiftPartDesc *d;
	uint64		part_id;
	SiftPart   *part;
	SiftGranuleDesc *dir;
	SiftColStats cs;
	bool		has_cs;
	SiftMStats	ms;
	bool		has_ms;
	const SiftVariantExcSummary *exc;	/* the granules and leaves that keep values apart (SEC_VARIANT_EXC), NULL: none */
	uint32		nexc;
	const int16 *phys;			/* the column of the part that holds each leaf (sift_f2_store_part_phys), NULL: the part's columns are the leaves */
	uint32		ng;
	uint32		parts;			/* parts represented by this sample */
	uint64		rows;			/* rows in its stratum */
	uint64		min_granules;
	double		granule_weight;
} CardPart;

typedef struct CardSample
{
	int			part;			/* of the chosen parts */
	uint32		g;
	double		weight;
} CardSample;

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

typedef struct CardPartKey { RelFileLocator locator; BlockNumber blk; uint64 gen; } CardPartKey;
typedef struct CardPartMemo { CardPartKey key; SiftPart *part; SiftPartReadPage page; } CardPartMemo;

static SiftPart *
card_open_part(Relation rel, const SiftPartDesc *d, uint32 part_id)
{
	static HTAB *parts;
	static uint64 epoch;
	uint64		plan;
	MemoryContext cx = (d->ext_flags & SIFT_PART_EXT_REMOTE) == 0 ? sift_col_plan_memo(&plan) : NULL;
	CardPartKey key = {0};
	CardPartMemo *entry;
	MemoryContext old;
	SiftPart   *part;

	if (cx == NULL)
		return sift_part_open_desc(rel, d, part_id);
	if (epoch != plan)
	{
		HASHCTL		ctl = {.keysize = sizeof(CardPartKey),.entrysize = sizeof(CardPartMemo),.hcxt = cx};
		parts = hash_create("sift planning card parts", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		epoch = plan;
	}
	key.locator = rel->rd_locator;
	key.blk = d->header_blk;
	key.gen = d->part_gen;
	if ((entry = hash_search(parts, &key, HASH_FIND, NULL)) != NULL)
		return entry->part;
	old = MemoryContextSwitchTo(cx);
	part = sift_part_open_desc(rel, d, part_id);
	MemoryContextSwitchTo(old);
	entry = hash_search(parts, &key, HASH_ENTER, NULL);
	entry->part = part;
	entry->page.part = NULL;
	part->read_page = &entry->page;
	return part;
}

static uint64 min_granules(uint64 rows) { return rows / SIFT_GRANULE_ROWS + (rows % SIFT_GRANULE_ROWS != 0); }

static int
choose_parts(Relation index, const SiftF2Store *store, const SiftPlanSnapshot *plan, CardPart *out, uint32 total, uint64 *read_rows, bool read_stats)
{
	const int	n = Min(total, SIFT_AGG_CARD_PARTS);
	int			stratum = 0;
	uint32		seq = 0;
	for (int i = 0; i < plan->npartitions; i++)
		for (int j = 0; j < plan->partlists[i].nparts; j++, seq++)
		{
			const SiftPartDesc *d = &plan->partlists[i].parts[j];
			const uint32 lo = (uint64) stratum * total / n;
			const uint32 hi = (uint64) (stratum + 1) * total / n;
			CardPart   *p = &out[stratum];
			p->parts = hi - lo;
			p->rows += d->nrows;
			p->min_granules += min_granules(d->nrows);
			if (seq == lo + (hi - lo) / 2)
			{
				p->pi = i;
				p->d = d;
				p->part_id = plan->partitions[i].part_id;
			}
			if (seq + 1 == hi)
				stratum++;
		}
	*read_rows = 0;
	for (int k = 0; k < n; k++)
	{
		CardPart   *p = &out[k];
		p->part = card_open_part(index, p->d, (uint32) p->part_id);
		p->ng = p->part->hdr.ngranules;
		p->dir = sift_part_granule_dir(index, p->part);
		p->phys = store != NULL ? sift_f2_store_part_phys(store, store->host->build_col_map(store, index, p->part, CurrentMemoryContext), CurrentMemoryContext) : NULL;
		*read_rows += p->d->nrows;
	}
	for (int k = 0; read_stats && k < n; k++)
	{
		uint64		len,
					mlen;
		void	   *blob = sift_part_read_section(index, out[k].part, SEC_COL_STATS, &len);
		void	   *mblob = sift_part_read_section(index, out[k].part, SEC_MERGEABLE_STATS, &mlen);
		out[k].has_cs = blob != NULL && sift_col_stats_open(blob, len, out[k].part->hdr.ncols, out[k].ng, &out[k].cs) == NULL;
		out[k].has_ms = mblob != NULL && sift_mstats_open(mblob, mlen, out[k].part->hdr.ncols, out[k].ng, &out[k].ms) == NULL;
		out[k].exc = sift_part_read_section(index, out[k].part, SEC_VARIANT_EXC, &len);
		out[k].nexc = out[k].exc != NULL ? len / sizeof(SiftVariantExcSummary) : 0;
	}
	return n;
}

static int part_col(const CardPart *p, int leaf) { return p->phys != NULL ? p->phys[leaf] : leaf; }

static int
col_leaf(const CardPart *p, int ncols, int col)
{
	for (int leaf = 0; leaf < ncols; leaf++)
		if (part_col(p, leaf) == col)
			return leaf;
	return -1;
}

/*
 * The values of each leaf a sampled granule keeps apart in a chunk that overflowed (a value of another JSON type, not a JSON null, which the chunk holds as a kind): the rows a scan reads again
 * from the heap. Only the header of a sampled granule that keeps exceptions is read
 */
static void
sample_unheld(Relation index, const CardPart *parts, const CardSample *at, uint32 nsample, int ncols, double *unheld)
{
	for (uint32 s = 0; s < nsample; s++)
	{
		const CardPart *p = &parts[at[s].part];
		SiftLazyGranule lg;
		SiftGranuleView v;
		bool		open = false;
		for (uint32 i = 0; i < p->nexc; i++)
		{
			const SiftVariantExcSummary *e = &p->exc[i];
			const int	leaf = e->granule == at[s].g ? col_leaf(p, ncols, e->col) : -1;
			if (leaf < 0)
				continue;
			if (!open)
			{
				sift_lazy_granule_open_desc(index, p->part, e->granule, &p->dir[e->granule], &lg);
				v = sift_granule_open_part(index, p->part, lg.rec, lg.gd.data_len, &lg.gd);
				open = true;
			}
			unheld[leaf] += (v.hdr->chunks[e->col + 1].flags & SIFT_CHUNK_HAS_OVERFLOW) ? e->n_entries * ((double) p->rows / Max(p->d->nrows, 1)) : 0;
		}
	}
}

static SiftZone *
part_zones(Relation index, SiftPart *part, const F2CardPart *p, int leaf)
{
	const SiftSecDirEntry *zs = sift_part_section(part, SEC_ZONES);
	const int	col = p->phys != NULL ? p->phys[leaf] : leaf;
	SiftZone   *z;
	if (col < 0 || zs == NULL || zs->len != (uint64) part->hdr.ncols * p->ng * sizeof(SiftZone))
		return NULL;
	z = palloc(p->ng * sizeof(SiftZone));
	sift_part_read_section_bytes(index, part, zs, (uint64) col * p->ng * sizeof(SiftZone), (uint64) p->ng * sizeof(SiftZone), z);
	return z;
}

/* the zone of a granule for the estimator: the integer range when it has one, and whether the key of a document leaf is on none or all of its rows whatever the type of its values */
static SiftCardZone
card_zone(const SiftZone *z)
{
	const bool	ints = sift_zone_has_int_range(z);
	return (SiftCardZone) {.min = ints ? z->min : INT64_MIN,.max = ints ? z->max : INT64_MAX,.nnull = z->nnull,
	.flags = (z->flags & SIFT_ZONE_KEY_ALL_ABSENT ? SIFT_CZONE_KEY_NONE : 0) | (z->flags & SIFT_ZONE_KEY_ALL_PRESENT ? SIFT_CZONE_KEY_ALL : 0)};
}

typedef struct LeafFold
{
	SiftCardZone *z;			/* the zones of every granule of the chosen parts, in order */
	uint32	   *nrows;
	double	   *weights;
	uint32		n;
	bool		ints;			/* every zone has a range */
	bool		zones;			/* every chosen part keeps zones */
	double		rows;
	double		null_rows;
	double		key_rows;
	bool		key_known;
} LeafFold;

static void
fold_leaf(Relation index, const F2CardPart *parts, int nparts, int leaf, uint32 max_granules, LeafFold *lf, SiftF2ZoneFold *zf)
{
	lf->ints = lf->zones = lf->key_known = true;
	lf->n = 0;
	lf->rows = lf->null_rows = lf->key_rows = 0;
	for (int k = 0; k < nparts; k++)
	{
		SiftPart   *part = card_open_part(index, &parts[k].d, (uint32) parts[k].part_id);
		const SiftZone *z = part_zones(index, part, &parts[k], leaf);
		const double weight = (double) parts[k].rows / Max(parts[k].d.nrows, 1);
		if (z == NULL)
		{
			lf->zones = false;
			continue;
		}
		for (uint32 g = 0; g < parts[k].ng && lf->n < max_granules; g++)
		{
			const uint32 nr = parts[k].gnrows[g];
			lf->z[lf->n] = card_zone(&z[g]);
			lf->weights[lf->n] = weight;
			lf->rows += nr * weight;
			lf->null_rows += Min(z[g].nnull, nr) * weight;
			lf->nrows[lf->n++] = nr;
			lf->ints &= sift_zone_has_int_range(&z[g]) || z[g].nnull >= nr;
			if (sift_zone_has_int_range(&z[g]))
				sift_f2_zone_fold_add(zf, &lf->z[lf->n - 1], nr);
			if (z[g].flags & SIFT_ZONE_KEY_ALL_PRESENT)
				lf->key_rows += nr * weight;
			else
				lf->key_known &= (z[g].flags & SIFT_ZONE_KEY_ALL_ABSENT) != 0;
		}
		pfree((SiftZone *) z);
	}
}

static void
fill_leaf(SiftColCardStats *cs, const LeafFold *lf, const SiftF2ZoneFold *zf, bool all_parts, uint64 total_rows, SiftF2Step *scratch)
{
	cs->total_rows = total_rows;
	cs->flags |= SIFT_CSTAT_KEY_LEAF;
	if (!all_parts || !lf->zones)
		cs->flags |= SIFT_CSTAT_SAMPLED;
	if (lf->zones)
	{
		const double scale = all_parts ? 1.0 : (double) total_rows / Max(lf->rows, 1.0);
		cs->null_rows = (uint64) Min(lf->null_rows * scale, (double) total_rows);
		if (lf->key_known)
		{
			cs->flags |= SIFT_CSTAT_HAS_KEY_PRESENT;
			cs->key_present_rows = (uint64) Min(lf->key_rows * scale, (double) total_rows);
		}
	}
	if (lf->zones && lf->ints && zf->any)
	{
		cs->flags |= SIFT_CSTAT_HAS_RANGE;
		cs->min_i64 = zf->min;
		cs->max_i64 = zf->max;
		sift_f2_zone_shape(lf->z, lf->nrows, lf->n, zf->min, zf->max, &cs->zone_overlap_ratio, &cs->zone_monotonicity);
		if (!(cs->flags & SIFT_CSTAT_HAS_HIST) && sift_f2_zone_hist(lf->z, lf->nrows, lf->weights, lf->n, zf->min, zf->max, cs->hist_bounds, scratch) > 0)
		{
			cs->flags |= SIFT_CSTAT_HAS_HIST;
			cs->n_hist = SIFT_CARD_HIST_BUCKETS;
		}
	}
	cs->avg_dec_bytes_row = Max(8.0, cs->avg_comp_bytes_row);
}

/* What the statistics are folded over: the leaves of the relation, whether its partitions are ranges of a time column, and whether it keeps scope summaries */
typedef struct CardRel
{
	int			ncols;
	bool		timed;
	uint32		schema_hash;
	const SiftF2Store *store;	/* of a sift_table, whose parts may hold fewer or other columns than its leaves; NULL for an index */
} CardRel;

static CardRel card_rel(Relation rel, bool is_table);
static void card_shm_update_col(Relation rel, const F2CardView *fv, uint32 col);

static Size
view_size(uint32 ncols, uint32 nparts, uint32 nsample)
{
	return MAXALIGN(sizeof(F2CardView)) + MAXALIGN(ncols * sizeof(SiftColCardStats)) + MAXALIGN(nparts * sizeof(SiftCardPartition)) +
		MAXALIGN(nsample * sizeof(SiftSampleGranule)) + MAXALIGN(ncols) + MAXALIGN(ncols * sizeof(SiftCardZone *));
}

static uint64
copy_chosen_parts(F2CardView *fv, const CardPart *chosen, int nchosen, int ncols)
{
	uint64		granules = 0;
	for (int k = 0; k < nchosen; k++)
	{
		F2CardPart *fp = &fv->chosen[k];
		fp->d = *chosen[k].d;
		fp->part_id = chosen[k].part_id;
		fp->rows = chosen[k].rows;
		fp->ng = chosen[k].ng;
		fp->gnrows = palloc(Max(fp->ng, 1) * sizeof(uint32));
		for (uint32 g = 0; g < fp->ng; g++)
			fp->gnrows[g] = chosen[k].dir[g].nrows;
		if (chosen[k].phys != NULL)
		{
			fp->phys = palloc(Max(ncols, 1) * sizeof(int16));
			memcpy(fp->phys, chosen[k].phys, ncols * sizeof(int16));
		}
		granules += chosen[k].ng;
	}
	return granules;
}

static void
hydrate_chosen(Relation rel, F2CardView *fv, MemoryContext work)
{
	const SiftPlanSnapshot *plan = sift_plan_cache_get(rel, work);
	const CardRel cr = card_rel(rel, fv->is_table);
	CardPart	chosen[SIFT_AGG_CARD_PARTS];
	uint32		total_parts = 0;
	uint64		read_rows = 0,
				granules;
	int			nchosen;
	MemoryContext prev;
	memset(chosen, 0, sizeof(chosen));
	if (fv->has_shm_key && (cr.schema_hash != fv->shm_key.schema_hash || (uint32) cr.ncols != fv->view.ncols))
	{
		fv->nchosen = fv->granules = 0;
		fv->needs_chosen = fv->has_shm_key = false;
		fv->sample_stale = true;
		return;
	}
	for (int i = 0; i < plan->npartitions; i++)
		total_parts += plan->partlists[i].nparts;
	nchosen = choose_parts(rel, cr.store, plan, chosen, total_parts, &read_rows, false);
	prev = MemoryContextSwitchTo(fv->cx);
	granules = copy_chosen_parts(fv, chosen, nchosen, cr.ncols);
	MemoryContextSwitchTo(prev);
	if (fv->has_shm_key && (plan->manifest_version != fv->shm_key.manifest_version || granules != fv->granules))
	{
		fv->has_shm_key = false;
		fv->sample_stale = true;
		fv->live = plan->total_rows > plan->total_dead ? plan->total_rows - plan->total_dead : 0;
		fv->all_parts = (uint32) nchosen == total_parts && !fv->view.has_l0;
	}
	fv->nchosen = (uint32) nchosen;
	fv->granules = (uint32) granules;
	fv->needs_chosen = false;
}

static void
ensure_col(const SiftCardStatsView *s, uint32 col)
{
	F2CardView *fv = (F2CardView *) s;
	SiftColCardStats *cs;
	SiftF2ZoneFold zf = {0};
	MemoryContext work, old;
	LeafFold	lf;
	SiftF2Step *scratch;
	Relation	rel;
	if (col >= fv->view.ncols || fv->col_loaded[col])
		return;
	cs = &((SiftColCardStats *) fv->view.cols)[col];
	if (fv->nchosen == 0 && !fv->needs_chosen)
	{
		lf = (LeafFold) {.ints = true,.zones = true,.key_known = true};
		fill_leaf(cs, &lf, &zf, fv->all_parts, fv->live, NULL);
		fv->col_loaded[col] = 1;
		return;
	}
	rel = relation_open(fv->relid, AccessShareLock);
	work = AllocSetContextCreateInternal(CurrentMemoryContext, "sift card leaf", ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, SIFT_MEM_MAX_BLOCK);
	old = MemoryContextSwitchTo(work);
	if (fv->needs_chosen)
		hydrate_chosen(rel, fv, work);
	if (fv->nchosen == 0)
	{
		lf = (LeafFold) {.ints = true,.zones = true,.key_known = true};
		fill_leaf(cs, &lf, &zf, fv->all_parts, fv->live, NULL);
	}
	else
	{
		lf.z = palloc(Max(fv->granules, 1) * sizeof(SiftCardZone));
		lf.nrows = palloc(Max(fv->granules, 1) * sizeof(uint32));
		lf.weights = palloc(Max(fv->granules, 1) * sizeof(double));
		scratch = palloc(Max(fv->granules, 1) * 2 * sizeof(SiftF2Step));
		fold_leaf(rel, fv->chosen, fv->nchosen, (int) col, fv->granules, &lf, &zf);
		fill_leaf(cs, &lf, &zf, fv->all_parts, fv->live, scratch);
		if (!fv->sample_stale && lf.zones && lf.n == fv->granules && fv->view.n_sample > 0 &&
			fv->stride > 0 && (uint64) (fv->view.n_sample - 1) * fv->stride < lf.n)
		{
			SiftCardZone *cz = MemoryContextAlloc(fv->cx, fv->view.n_sample * sizeof(SiftCardZone));
			for (uint32 i = 0; i < fv->view.n_sample; i++)
				cz[i] = lf.z[(uint64) i * fv->stride];
			fv->col_zones[col] = cz;
		}
	}
	fv->col_loaded[col] = 1;
	if (fv->has_shm_key && fv->nchosen > 0)
		card_shm_update_col(rel, fv, col);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(work);
	relation_close(rel, AccessShareLock);
}

/* what the parts of the index take that a scan of columns reads: the cubes of the pre-aggregates are read by the scans that answer from them only */
static uint64
column_bytes(const SiftPlanSnapshot *plan, const CardPart *chosen, int nchosen)
{
	double		cubes = 0,
				bytes = 0;

	for (int k = 0; k < nchosen; k++)
	{
		const SiftSecDirEntry *cube = sift_part_section(chosen[k].part, SEC_PREAGG);
		cubes += cube != NULL ? (double) cube->len * chosen[k].parts : 0;
		bytes += (double) chosen[k].d->nbytes * chosen[k].parts;
	}
	return bytes > 0 ? (uint64) ((double) plan->total_bytes * (1.0 - Min(cubes / bytes, 1.0))) : plan->total_bytes;
}

static SiftCardStatsView *
build_view(Relation index, const CardRel *f, const SiftPlanSnapshot *plan, bool has_l0, MemoryContext card_cx, SiftPlanCardPart *sampled, int *nsampled)
{
	/* MEM[MEM-COL-30]: transient card view work ctx (small sizes; SEC_ZONES are loaded lazily per referenced leaf; the view itself lives in card_cx under plan->cx) */
	MemoryContext work = AllocSetContextCreateInternal(CurrentMemoryContext, "sift card view", ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, SIFT_MEM_MAX_BLOCK);
	MemoryContext old = MemoryContextSwitchTo(work);
	const uint64 live = plan->total_rows - plan->total_dead;
	CardPart	chosen[SIFT_AGG_CARD_PARTS];
	uint32		total_parts = 0;
	uint64		read_rows,
				represented_rows = 0,
				granules = 0,
				full_granules = 0;
	int			nchosen;
	uint32		stride,
				nsample = 0;
	CardSample *at;
	F2CardView *fv;
	SiftCardStatsView *v;
	Size		off;
	char	   *base;
	double	   *unheld;
	memset(chosen, 0, sizeof(chosen));
	for (int i = 0; i < plan->npartitions; i++)
		total_parts += plan->partlists[i].nparts;
	nchosen = choose_parts(index, f->store, plan, chosen, total_parts, &read_rows, true);
	*nsampled = nchosen;
	for (int k = 0; k < nchosen; k++)
	{
		CardPart   *p = &chosen[k];
		const uint64 extra = p->ng - min_granules(p->d->nrows);
		const uint64 estimate = p->min_granules + extra * p->parts;
		sampled[k] = (SiftPlanCardPart) {.part_gen = p->d->part_gen,.header_blk = p->d->header_blk};
		granules += p->ng;
		full_granules += estimate;
		p->granule_weight = (double) estimate / Max(p->ng, 1);
		represented_rows += chosen[k].rows;
	}
	stride = sift_f2_sample_stride(granules, SIFT_CARD_SAMPLE_GRANULES);
	nsample = (uint32) ((granules + stride - 1) / stride);
	at = palloc(Max(nsample, 1) * sizeof(CardSample));
	for (uint32 s = 0, k = 0, g = 0; s < nsample; s++)
	{
		uint64		left = Min(stride, granules - (uint64) s * stride);
		while (g == chosen[k].ng)
			k++, g = 0;
		at[s] = (CardSample) {.part = (int) k,.g = g};
		while (left > 0)
		{
			uint32		take = Min(left, chosen[k].ng - g);
			at[s].weight += take * chosen[k].granule_weight;
			left -= take;
			g += take;
			if (g == chosen[k].ng)
				k++, g = 0;
		}
	}
	unheld = palloc0(Max(f->ncols, 1) * sizeof(double));
	sample_unheld(index, chosen, at, nsample, f->ncols, unheld);
	MemoryContextSwitchTo(card_cx);
	base = palloc0(view_size(f->ncols, plan->npartitions, nsample));
	fv = (F2CardView *) base;
	v = &fv->view;
	off = MAXALIGN(sizeof(F2CardView));
	v->cols = (SiftColCardStats *) (base + off);
	off += MAXALIGN(f->ncols * sizeof(SiftColCardStats));
	v->parts = (SiftCardPartition *) (base + off);
	off += MAXALIGN(plan->npartitions * sizeof(SiftCardPartition));
	v->sample = (SiftSampleGranule *) (base + off);
	off += MAXALIGN(nsample * sizeof(SiftSampleGranule));
	fv->col_loaded = (uint8 *) (base + off);
	off += MAXALIGN(f->ncols);
	fv->col_zones = (const SiftCardZone **) (base + off);
	v->col_zones = fv->col_zones;
	v->ensure_col = ensure_col;
	fv->cx = card_cx;
	fv->relid = RelationGetRelid(index);
	fv->nchosen = (uint32) nchosen;
	fv->granules = (uint32) granules;
	fv->stride = stride;
	fv->live = live;
	fv->represented_rows = represented_rows;
	(void) copy_chosen_parts(fv, chosen, nchosen, f->ncols);
	MemoryContextSwitchTo(work);
	v->total_live_rows = live;
	v->total_granules = full_granules;
	v->total_bytes = column_bytes(plan, chosen, nchosen);
	v->ncols = f->ncols;
	v->nparts = plan->npartitions;
	v->nfiles = total_parts;
	v->n_sample = nsample;
	v->has_l0 = has_l0;
	for (int i = 0; i < plan->npartitions; i++)
	{
		const SiftPartitionEntry *e = &plan->partitions[i];
		const bool	timed = f->timed && sift_partentry_bounds_time0(e);

		((SiftCardPartition *) v->parts)[i] = (SiftCardPartition) {.rows = e->total_rows - e->total_dead,
		.lo = timed ? e->time_min[0] : INT64_MIN,.hi = timed ? e->time_max[0] : INT64_MAX};
	}
	fv->all_parts = nchosen == total_parts && !v->has_l0;
	for (uint32 s = 0; s < nsample; s++)
		((SiftSampleGranule *) v->sample)[s] = (SiftSampleGranule) {.part_idx = chosen[at[s].part].pi,.nrows = chosen[at[s].part].dir[at[s].g].nrows,
		.tid_min = chosen[at[s].part].dir[at[s].g].tid_min,.tid_max = chosen[at[s].part].dir[at[s].g].tid_max,.weight = (float4) at[s].weight};
	{
		F2CardMStatsSrc msrcs[SIFT_AGG_CARD_PARTS];
		for (int k = 0; k < nchosen; k++)
			msrcs[k] = (F2CardMStatsSrc) {.cs = chosen[k].cs,.has_cs = chosen[k].has_cs,.ms = chosen[k].ms,.has_ms = chosen[k].has_ms,.weight = (double) chosen[k].rows / Max(chosen[k].d->nrows, 1),.part_rows = chosen[k].d->nrows,.phys = chosen[k].phys};
		v->n_joints = sift_f2_card_fold_mstats_joints(msrcs, nchosen, f->ncols, read_rows, live, fv->joints);
		v->joints = v->n_joints > 0 ? fv->joints : NULL;
		for (int c = 0; c < f->ncols; c++)
		{
			SiftColCardStats *cs = &((SiftColCardStats *) v->cols)[c];
			cs->col = (uint16) c;
			cs->total_rows = live;
			sift_f2_card_fill_col_stats(cs, msrcs, nchosen, c, read_rows, represented_rows, live);
			cs->avg_dec_bytes_row = Max(8.0, cs->avg_comp_bytes_row);
			cs->unheld_rows = Min((uint64) (unheld[c] * stride * live / Max((double) represented_rows, 1.0)), live);
		}
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(work);
	return v;
}

/* the leaves of an index, or of the store of a sift_table, whose parts are read the same way */
static CardRel
card_rel(Relation rel, bool is_table)
{
	const SiftF2Store *s = is_table ? sift_f2_store_open(rel) : NULL;
	const SiftF2Rel *f = is_table ? NULL : sift_f2_rel(rel);

	if (is_table)
		return (CardRel) {.ncols = s->ncols,.timed = s->spec.time_cols[0] > 0,.schema_hash = s->schema->hash,.store = s};
	return (CardRel) {.ncols = f->ncols,.timed = f->spec.time_cols[0] > 0,.schema_hash = sift_col_rel(rel)->schema->hash};
}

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

static bool
card_shm_make_key(Relation rel, const CardRel *cr, bool is_table, const SiftPlanSnapshot *plan, bool has_l0, CardShmKey *out)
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

static SiftCardStatsView *
card_shm_load(Relation rel, const CardShmKey *key, MemoryContext card_cx, SiftPlanCardPart *sampled, int *nsampled)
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
	base = palloc0(view_size(copy->ncols, copy->nparts, copy->n_sample));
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
	v->ensure_col = ensure_col;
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

static void
card_shm_store(Relation rel, const CardShmKey *key, const F2CardView *fv,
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

static void
card_shm_update_col(Relation rel, const F2CardView *fv, uint32 col)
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

typedef struct CardViewMemoKey
{
	Oid			relid;
	bool		is_table;
} CardViewMemoKey;

typedef struct CardViewMemo
{
	CardViewMemoKey key;
	uint64		inval;
	CommandId	cid;
	const SiftCardStatsView *view;
} CardViewMemo;

static HTAB *
card_view_memo_table(MemoryContext cx, uint64 plan)
{
	static HTAB *views;
	static uint64 epoch;

	if (epoch != plan)
	{
		HASHCTL		ctl = {.keysize = sizeof(CardViewMemoKey), .entrysize = sizeof(CardViewMemo), .hcxt = cx};

		views = hash_create("sift planning card views", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		epoch = plan;
	}
	return views;
}

const SiftCardStatsView *
sift_f2_agg_card_view(Oid relid, bool is_table)
{
	uint64		memo_plan;
	MemoryContext cx = sift_col_plan_memo(&memo_plan);
	HTAB	   *views = NULL;
	CardViewMemoKey mkey = {0};
	uint64		inval = 0;
	CommandId	cid = 0;
	Relation	rel;
	const SiftPlanSnapshot *plan;
	CardRel		cr;
	bool		has_l0;
	const SiftCardStatsView *cached;

	if (cx != NULL)
	{
		CardViewMemo *entry;

		mkey.relid = relid;
		mkey.is_table = is_table;
		inval = SharedInvalidMessageCounter;
		cid = GetCurrentCommandId(false);
		views = card_view_memo_table(cx, memo_plan);
		entry = hash_search(views, &mkey, HASH_FIND, NULL);
		if (entry != NULL && entry->inval == inval && entry->cid == cid)
			return entry->view;
	}

	rel = relation_open(relid, AccessShareLock);
	plan = sift_plan_cache_get_plan(rel);
	cr = card_rel(rel, is_table);
	has_l0 = sift_plan_tail_stats(rel, &plan, cx != NULL ? cx : CurrentMemoryContext).has_l0;
	cached = sift_plan_card_get(plan);

	if (am_leaf_plan == 0 || plan->checked_plan != am_leaf_plan)
	{
		sift_stat_add(SIFT_STAT_LEAF_CHECKED, 1);
		((SiftPlanSnapshot *) plan)->checked_plan = am_leaf_plan;
	}
	if (!sift_plan_card_built(plan, cr.schema_hash) || (cached != NULL && cached->has_l0 != has_l0))
	{
		MemoryContext card_cx = NULL;
		SiftPlanCardPart sampled[SIFT_AGG_CARD_PARTS];
		int			nsampled = 0;
		SiftCardStatsView *view = NULL;

		if (plan->total_rows > plan->total_dead)
		{
			CardShmKey	shm_key;
			bool		can_shm = card_shm_make_key(rel, &cr, is_table, plan, has_l0, &shm_key);

			card_cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache card stats");
			if (can_shm)
				view = card_shm_load(rel, &shm_key, card_cx, sampled, &nsampled);
			if (view != NULL)
				sift_stat_add(SIFT_STAT_LEAF_SHARED, 1);
			else
			{
				view = build_view(rel, &cr, plan, has_l0, card_cx, sampled, &nsampled);
				((F2CardView *) view)->is_table = is_table;
				if (can_shm)
				{
					((F2CardView *) view)->has_shm_key = true;
					((F2CardView *) view)->shm_key = shm_key;
					card_shm_store(rel, &shm_key, (const F2CardView *) view, sampled, nsampled);
				}
				sift_stat_add(SIFT_STAT_LEAF_BUILT, 1);
			}
		}
		sift_plan_card_put(plan, view, card_cx, cr.schema_hash, sampled, nsampled);
	}
	cached = sift_plan_card_get(plan);
	relation_close(rel, AccessShareLock);
	if (views != NULL)
	{
		CardViewMemo *entry = hash_search(views, &mkey, HASH_ENTER, NULL);

		*entry = (CardViewMemo) {.key = mkey,.inval = inval,.cid = cid,.view = cached};
	}
	return cached;
}
