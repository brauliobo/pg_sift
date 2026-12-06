/*
 * col/f1/maint/merge_pick.c - the choice of the segments a merge or a rewrite takes
 * dead rows, shared superblocks, the end state of an index, the windows of the rewrite of a key-cut index
 */
#include "postgres.h"
#include "bm25/merge/merge.h"
#include "col/f1/maint/int.h"
#include "col/f1/point.h"
#include "core/cmp.h"
#include "core/limits.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/f1/dirpart.h"

/*
 * Does the rewrite of a lone segment pay when dead_rewrite_pct is 0? (A unit that has net pre-aggregates costs a query what a clean one does.) A query reads a unit with a dead row net of the dead rows, about SIFT_COL_DEAD_ROW instructions each,
 * and by its rows, about SIFT_COL_DEAD_SCAN_ROW instructions each, once more than a tenth of the unit is dead: min(dead * 700, rows * 58) a unit (a grouped count and sum over 1,000,000
 * rows: 36 M with 5% of them dead in every unit, 58 M with 10%, 55 M with 20%; 300,000 rows: 13.5, 17.5, 16.7 M). The rewrite re-encodes every live row, 800 + 230 * bytes
 * instructions (1,000,000 rows: 2,200 at 6.2 bytes a row, 4,600 at 16.5 with three order arrays; one price a byte fits the chunks and the order arrays). It pays once the
 * SIFT_COL_DEAD_SCANS scans between two VACUUMs of the dirty units cost more; a segment half dead is rewritten whatever the scans, for the space.
 */
static bool
rewrite_pays(SiftColSegment *seg, const SiftSegEntry *e)
{
	uint64		live = sift_cseg_live_rows(seg),
				scan = 0,
				row_cost = SIFT_COL_REWRITE_ROW + SIFT_COL_REWRITE_BYTE * e->bytes / Max(e->ndocs, 1);
	uint64	   *bits = palloc(SIFT_COL_NWORDS(SIFT_COL_UNIT_MAX_ROWS) * sizeof(uint64));

	if (live * 2 <= e->ndocs)
		return true;
	for (uint32 u = 0; u < seg->nsb; u++)
	{
		uint32		n = seg->sbdir[u].nrows,
					dead = 0;

		if (!sift_cseg_dirty(seg, u))
			continue;
		sift_cseg_live(seg, u, bits);
		for (uint32 w = 0; w < SIFT_COL_NWORDS(n); w++)
			dead += pg_popcount64(bits[w]);
		dead = n - dead;
		if (sift_cseg_net_has(seg, u, dead))
			continue;			/* the unit answers from its net pre-aggregates (col/f1/seg/net.c) as a clean one does */
		scan += Min((uint64) dead * SIFT_COL_DEAD_ROW, (uint64) n * SIFT_COL_DEAD_SCAN_ROW);
	}
	pfree(bits);
	return scan * SIFT_COL_DEAD_SCANS >= live * row_cost;
}

/* A segment worth a rewrite alone: more dead rows than dead_rewrite_pct (0: when the rewrite pays), or an overflow flag that only dead rows account for */
bool
sift_col_mostly_dead(Relation index, const SiftSegEntry *e)
{
	SiftColSegment *seg;
	bool		dead;
	int			pct = sift_col_options(index)->dead_rewrite_pct;

	if (!(e->flags & SIFT_SEG_DIRTY))
		return false;
	seg = sift_cseg_open(index, e, CurrentMemoryContext);
	dead = pct ? sift_cseg_live_rows(seg) * 100 < e->ndocs * (100 - pct) : rewrite_pays(seg, e);
	dead = dead || sift_cseg_stale_ovf(seg);
	sift_cseg_close(seg);
	return dead;
}

typedef struct SpanIv
{
	uint32		lo;
	uint32		hi;
	int			seg;
} SpanIv;

typedef struct SegShare
{
	int			a;
	int			b;
	uint64		len;
} SegShare;

static int
span_iv_cmp(const void *x, const void *y)
{
	const SpanIv *a = x,
			   *b = y;

	return a->lo != b->lo ? SIFT_CMP3(a->lo, b->lo) : a->hi != b->hi ? SIFT_CMP3(a->hi, b->hi) : SIFT_CMP3(a->seg, b->seg);
}

static int
seg_share_cmp(const void *x, const void *y)
{
	const SegShare *a = x,
			   *b = y;

	return a->a != b->a ? SIFT_CMP3(a->a, b->a) : SIFT_CMP3(a->b, b->b);
}

/*
 * Do the segments share no more than `allowed` superblocks pairwise (maint_share_superblock of every pair)? The spans of all of them are swept once in the order of their first superblock, each
 * against the spans still open; the superblocks two segments share are summed by pair after.
 */
static bool
spans_apart(const SbSpans *span, int n, int allowed)
{
	uint32		m = 0,
				nact = 0,
				nshare = 0,
				cap = 0;
	SpanIv	   *iv;
	uint32	   *act;
	SegShare   *share = NULL;
	bool		apart = true;

	for (int i = 0; i < n; i++)
		m += span[i].n;
	iv = palloc(Max(m, 1) * sizeof(SpanIv));
	act = palloc(Max(m, 1) * sizeof(uint32));
	m = 0;
	for (int i = 0; i < n; i++)
		for (uint32 k = 0; k < span[i].n; k++)
			iv[m++] = (SpanIv) {span[i].r[k].lo, span[i].r[k].hi, i};
	qsort(iv, m, sizeof(SpanIv), span_iv_cmp);
	for (uint32 k = 0; k < m && apart; k++)
	{
		for (uint32 q = 0; q < nact && apart;)
		{
			const SpanIv *a = &iv[act[q]];
			uint64		len;

			if (a->hi < iv[k].lo)
			{
				act[q] = act[--nact];
				continue;
			}
			q++;
			if (a->seg == iv[k].seg)
				continue;
			len = (uint64) Min(a->hi, iv[k].hi) - iv[k].lo + 1;
			apart = len <= allowed;
			if (apart && nshare == cap)
			{
				cap = Max(16, cap * 2);
				share = share ? repalloc(share, cap * sizeof(SegShare)) : palloc(cap * sizeof(SegShare));
			}
			if (apart)
				share[nshare++] = (SegShare) {Min(a->seg, iv[k].seg), Max(a->seg, iv[k].seg), len};
		}
		act[nact++] = k;
	}
	if (apart && nshare > 1)
	{
		qsort(share, nshare, sizeof(SegShare), seg_share_cmp);
		for (uint32 s = 0, e; s < nshare && apart; s = e)
		{
			uint64		total = 0;

			for (e = s; e < nshare && seg_share_cmp(&share[s], &share[e]) == 0; e++)
				total += share[e].len;
			apart = total <= allowed;
		}
	}
	pfree(iv);
	pfree(act);
	if (share)
		pfree(share);
	return apart;
}

/*
 * The tier merge of segments that are clean and share at most the superblock at their edge gain a reader nothing (the same units with the same pre-aggregates, one file
 * fewer to open) and writes all their bytes: a parallel build leaves such a tier, and at 100 million rows the first VACUUM after it would rewrite the index.
 * They are left alone when they total more than sift.vacuum_rewrite_limit and the directory has room for the ones that come.
 */
static bool
clean_apart(Relation index, const SiftDirSnapshot *snap, const SiftSegEntry *sel, int n)
{
	SiftColSegment **seg;
	SbSpans    *span;
	MemoryContext scx,
				old;
	uint64		bytes = 0;
	bool		apart = true;

	if (snap->nsegs > SIFT_MERGE_ENTRIES(SIFT_MERGE_FANIN))
		return false;
	for (int i = 0; i < n; i++)
	{
		if (sel[i].flags & (SIFT_SEG_DIRTY | SIFT_SEG_VERS))
			return false;
		bytes += sel[i].bytes;
	}
	if (bytes <= sift_vacuum_rewrite_cap())
		return false;
	scx = maint_segment_cx();
	old = MemoryContextSwitchTo(scx);
	seg = palloc(n * sizeof(SiftColSegment *));
	span = palloc(n * sizeof(SbSpans));
	for (int i = 0; i < n; i++)
	{
		seg[i] = sift_cseg_open(index, &sel[i], scx);
		span[i] = maint_seg_spans(seg[i]);
	}
	apart = spans_apart(span, n, 1);
	for (int i = 0; i < n; i++)
		sift_cseg_close(seg[i]);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scx);
	return apart;
}

bool		maint_force_bounded = false;

/* The segments of the run of fan consecutive ones of sel[0..n) that hold the fewest bytes, moved to the front of sel: a merge opens all its inputs, so a forced merge of many goes in passes of a bounded fan-in */
static int
cheapest_window(SiftSegEntry *sel, int n, int fan)
{
	uint64		sum = 0,
				best = PG_UINT64_MAX;
	int			at = 0;

	for (int i = 0; i < n; i++)
	{
		sum += sel[i].bytes;
		if (i >= fan)
			sum -= sel[i - fan].bytes;
		if (i >= fan - 1 && sum < best)
		{
			best = sum;
			at = i - fan + 1;
		}
	}
	memmove(sel, sel + at, fan * sizeof(SiftSegEntry));
	return fan;
}

/* The partitions the live bytes make of part_bytes (a key-cut partition is under three quarters of the size: the VACUUM space step moves a segment whole, within the bytes of a partition) */
uint64
maint_part_count(uint64 live_bytes, uint64 part_bytes, bool key_cut)
{
	uint64		share = key_cut ? part_bytes / 4 * 3 : part_bytes;

	return key_cut ? (live_bytes + share - 1) / share : (live_bytes + part_bytes / 2) / part_bytes;
}


/*
 * The segments a merge of an index wrote when it wrote as many as it read: its writer cut them where it cuts, so a merge of segments that all are such writes them
 * again as they are, and they are the end state of the tiers and of the rewrite.
 */
#define SETTLED_MAX (2 * SIFT_DIR_WIDE_MAX)

/* What a writer cuts by, besides the index: segments written under one cut are not the end state of another */
typedef struct SettledCut
{
	int			part_kb;
	int			work_mem_kb;
	int			segment_kb;
}			SettledCut;

static struct
{
	Oid			index;
	SettledCut	cut;
	int			n;
	int			next;
	int			cap;
	uint64	   *gens;			/* cap of the ring, then cap of the same in order (sorted_dirty: not made since the ring changed), for the lookup of the many segments of a pick */
	bool		sorted_dirty;
}			settled;

static SettledCut
settled_cut_now(void)
{
	SettledCut	cut = {.part_kb = maint_part_kb,.work_mem_kb = (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 1024)};

#ifdef SIFT_TESTING
	cut.segment_kb = sift_test_col_segment_kb;
#endif
	return cut;
}

static bool
settled_for(Oid index, SettledCut cut)
{
	return settled.index == index && memcmp(&settled.cut, &cut, sizeof(SettledCut)) == 0;
}

/* The segments are the end state of the cut that wrote them: a merge of them writes them as they are */
void
maint_segs_settle(Relation index, const SiftSegEntry *out, int nout)
{
	if (!settled_for(RelationGetRelid(index), settled_cut_now()))
	{
		settled.index = RelationGetRelid(index);
		settled.cut = settled_cut_now();
		settled.n = settled.next = 0;
	}
	settled.sorted_dirty = true;
	for (int i = 0; i < nout; i++)
	{
		if (settled.n == settled.cap && settled.cap < SETTLED_MAX)
		{
			settled.cap = Min(Max(settled.cap * 2, 2 * SIFT_DIR_POLICY_MAX), SETTLED_MAX);
			settled.gens = settled.gens ? repalloc(settled.gens, 2 * settled.cap * sizeof(uint64)) : MemoryContextAlloc(TopMemoryContext, 2 * settled.cap * sizeof(uint64));
		}
		settled.gens[settled.next] = out[i].gen;
		settled.next = (settled.next + 1) % settled.cap;
		settled.n = Min(settled.n + 1, settled.cap);
	}
}

void
maint_merge_settles(Relation index, const SiftSegEntry *in, int nin, const SiftSegEntry *out, int nout)
{
	if (nout >= nin)
		maint_segs_settle(index, out, nout);
}

/* Is gen among the n sorted ones */
static bool
gen_sorted_has(const uint64 *sorted, int n, uint64 gen)
{
	int			lo = 0,
				hi = n;

	SIFT_BISECT(int, m, lo, hi, sorted[m] < gen);
	return lo < n && sorted[lo] == gen;
}

bool
maint_merge_settled(Relation index, const SiftSegEntry *sel, int n)
{
	if (!settled_for(RelationGetRelid(index), settled_cut_now()))
		return false;
	if (n > 0 && settled.sorted_dirty)
	{
		if (settled.n > 0)
			memcpy(settled.gens + settled.cap, settled.gens, settled.n * sizeof(uint64));
		qsort(settled.gens + settled.cap, settled.n, sizeof(uint64), sift_cmp_u64);
		settled.sorted_dirty = false;
	}
	for (int i = 0; i < n; i++)
		if (!gen_sorted_has(settled.gens + settled.cap, settled.n, sel[i].gen))
			return false;
	return true;
}

/* The size the writer of a merge cuts a key-cut segment at: the partition size, in a test the allowance of its writer. 0: it writes one segment */
static uint64
merge_cut_bytes(bool key_cut)
{
	uint64		kb = maint_part_kb;

#ifdef SIFT_TESTING
	if (kb == 0 && key_cut && sift_test_col_segment_kb > 0 && !maint_after_build)
		kb = sift_test_col_segment_kb;
#endif
	return kb * 1024;
}

/* Are all of sel[0..n) in partitions the directory records: those share no key but at their bounds, and a lookup of a key reads one of them */
static bool
all_partitioned(Relation index, const SiftDirSnapshot *snap, const SiftSegEntry *sel, int n)
{
	SiftSegEntry *entries;
	SiftDirPart *part;
	int			np = sift_dir_parts_read(index, snap, &entries, &part),
				found = 0;
	uint64	   *sgen = palloc(Max(n, 1) * sizeof(uint64));

	for (int i = 0; i < n; i++)
		sgen[i] = sel[i].gen;
	qsort(sgen, n, sizeof(uint64), sift_cmp_u64);
	for (int k = 0; k < np; k++)
		for (uint32 e = part[k].first; e < part[k].first + part[k].n; e++)
			found += gen_sorted_has(sgen, n, entries[e].gen);
	pfree(sgen);
	return found == n;
}

/*
 * Force means merge to the minimum count of segments, so that a second force is a no-op: segments that are all partitions (from half the size to one and a half of
 * it: a merge cuts its partitions within that), clean, partitions of the directory when the index is cut by a key, and no more of them than the partitions their bytes make are the
 * minimum, and writing them again would give the same ones (an index built by a parallel build, or merged by a force, is there). A segment over the size is cut
 * again, as a smaller allowance asks.
 */
static bool
at_minimum(Relation index, const SiftMergePolicy *pol, const SiftDirSnapshot *snap, const SiftSegEntry *sel, int n)
{
	bool		key_cut = sift_col_is_index(index) && sift_col_key_cut(sift_col_rel(index));
	uint64		cut = merge_cut_bytes(key_cut),
				bytes = 0,
				rows = 0;

	if (cut == 0)
		return false;
	for (int i = 0; i < n; i++)
	{
		if (sel[i].bytes < cut / 2 || sel[i].bytes > cut / 2 * 3 || (sel[i].flags & (SIFT_SEG_DIRTY | SIFT_SEG_VERS)) || pol->mostly_dead(index, &sel[i]))
			return false;
		bytes += sel[i].bytes;
		rows += sel[i].ndocs;
	}
	return (uint64) n <= Max(maint_part_count(bytes, cut, key_cut), (rows + SIFT_CPOINT_BUILD_ROWS - 1) / SIFT_CPOINT_BUILD_ROWS) && (!key_cut || all_partitioned(index, snap, sel, n));
}

/* Of the segments of snap those the tiers may merge: not the immutable ones that are partitions, which the same merge would write again as they are */
void
maint_keep_overlays(SiftDirSnapshot *snap)
{
	int			k = 0;

	for (int i = 0; i < snap->nsegs; i++)
		if (snap->segs[i].kind != SIFT_SEG_IMMUTABLE || !maint_is_partition(&snap->segs[i]))
			snap->segs[k++] = snap->segs[i];
	snap->nsegs = k;
}

static bool
is_overlay(const SiftSegEntry *e)
{
	return e->kind == SIFT_SEG_IMMUTABLE && !(e->flags & (SIFT_SEG_SCOPE | SIFT_SEG_UNIT)) && !maint_is_partition(e);
}

/*
 * The fanin or more overlays of one tier that are consecutive in the key (e[0..n) are the entries of the partitions in key order, a partition between two overlays ends a run), at
 * most twice the fanin, else the first fanin of the longest run when there are more overlays than the directory keeps. A merge cuts its output over the key range of its inputs:
 * overlays picked by their size alone leave partitions that meet the ones between them, and the rewrite writes all of those again to make them disjoint.
 */
static int
pick_key_run(const SiftMergePolicy *pol, const SiftSegEntry *e, int n, SiftSegEntry *sel)
{
	int			fanin = pol->fanin,
				longest = 0,
				longest_at = 0,
				nover = 0;

	for (int i = 0; i < n; i++)
		nover += is_overlay(&e[i]);
	for (int s = 0, end; s < n; s = end + 1)
	{
		for (end = s; end < n && is_overlay(&e[end]); end++)
			;
		if (end - s > longest)
		{
			longest = end - s;
			longest_at = s;
		}
		for (int i = s; i + fanin <= end; i++)
			if (sift_merge_same_tier(pol, &e[i], fanin))
			{
				int			k = fanin;

				while (k < 2 * fanin && i + k < end && sift_merge_same_tier(pol, &e[i], k + 1))
					k++;
				memcpy(sel, &e[i], k * sizeof(SiftSegEntry));
				return k;
			}
	}
	if (longest < 2 || nover <= SIFT_MERGE_ENTRIES(fanin))
		return 0;
	memcpy(sel, &e[longest_at], Min(longest, fanin) * sizeof(SiftSegEntry));
	return Min(longest, fanin);
}

/* The overlays the tiers merge: those of no partition hold rows of every key and merge by their sizes, those of the partitions as a run of the key (pick_key_run) */
static int
pick_overlays(Relation index, const SiftMergePolicy *pol, const SiftDirSnapshot *snap, SiftSegEntry *sel)
{
	SiftSegEntry *entries;
	SiftDirPart *part;
	int			np = sift_dir_parts_read(index, snap, &entries, &part),
				nhead = np > 0 ? part[0].first : 0,
				k = 0,
				n;
	SiftDirSnapshot *overlays = sift_dir_copy(snap);

	if (np == 0)
		maint_keep_overlays(overlays);
	else
	{
		for (int i = 0; i < nhead; i++)
			if (is_overlay(&entries[i]))
				overlays->segs[k++] = entries[i];
		overlays->nsegs = k;
	}
	n = sift_merge_pick(index, pol, overlays, false, sel);
	sift_dir_free(overlays);
	return n > 0 || np == 0 ? n : pick_key_run(pol, entries + nhead, part[np - 1].first + part[np - 1].n - nhead, sel);
}

static int
maint_merge_fanin(int nparticipants)
{
	return (int) Min(Max(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, nparticipants, 1) * 2 / 5 / MERGE_PER_INPUT_BYTES, 2),
					 sift_limit(merge_fanin, MERGE_MAX_FANIN));
}

/* the processes that may share a merge: the leader and the workers the merge may ask for */
static int
maint_merge_participants(void)
{
	return 1 + Max(maint_after_build ? maint_merge_workers : max_parallel_maintenance_workers, 0);
}

static int
pick_merge(Relation index, const SiftDirSnapshot *snap, bool force, SiftSegEntry *sel)
{
	SiftMergePolicy pol = {.tier_base = (uint64) sift_col_options(index)->write_buffer_limit * 1024, .fanin = SIFT_MERGE_FANIN, .mostly_dead = sift_col_mostly_dead};
	int			n;

	maint_use_partitions(index, snap);
	maint_force_bounded = false;
	if (force)
	{
		n = sift_merge_pick(index, &pol, snap, true, sel);
		if (n > 0 && at_minimum(index, &pol, snap, sel, n))
			return 0;
		if (n > maint_merge_fanin(maint_merge_participants()))
		{
			n = cheapest_window(sel, n, maint_merge_fanin(maint_merge_participants()));
			maint_force_bounded = true;
		}
		return n > 0 && maint_merge_settled(index, sel, n) ? 0 : n;
	}
	if (maint_part_kb == 0)
	{
		n = sift_merge_pick(index, &pol, snap, false, sel);
		return n > 0 && (maint_merge_settled(index, sel, n) || clean_apart(index, snap, sel, n)) ? sift_merge_pick_dead(index, &pol, snap, sel) : n;
	}
	/* the tiers merge the overlays: the partitions of the same size would go back into one segment, and wait for their rewrite (or for the dead rows to fill them) */
	n = pick_overlays(index, &pol, snap, sel);
	if (n > 0 && !maint_merge_settled(index, sel, n) && !clean_apart(index, snap, sel, n))
		return n;
	return (n = maint_pick_big_overlays(index, snap, sel)) > 0 ? n : sift_merge_pick_dead(index, &pol, snap, sel);
}

/* The segments a step of the merge takes: those the tiers pick, no more than a merge opens at once (a forced merge goes on in passes, a tier merge at the next step) */
int
maint_pick_merge(Relation index, const SiftDirSnapshot *snap, bool force, SiftSegEntry *sel)
{
	int			n = pick_merge(index, snap, force, sel),
				k = maint_merge_fanin(maint_merge_participants());

	return !force && n > k ? cheapest_window(sel, n, k) : n;
}

/* Units of the segment that hold a dead row its net pre-aggregates do not answer for (col/f1/seg/net.c): the rest read as clean ones */
uint32
maint_dirty_units(SiftColSegment *seg)
{
	return sift_cseg_net_uncovered(seg);
}

/*
 * A merge outside a build whose output is one segment (under a partition: the memory of its writer is what the merge of one process needs) is made by the
 * backend and 2 of its max_parallel_maintenance_workers workers, a slice of the key range each, from MERGE_PAR_BYTES of input, and leaves 3 segments disjoint in the key
 * (a query reads them as it reads one). Every participant decodes the rows of the inputs and writes its share: the instructions rise 2 to 4%, the blocks 7 to 8% and the
 * index 3% for the 3 segments (5 to 7% for 5, which is why there are 3: 4 workers do not shorten the wall time, 631 against 623 ms at 1,000,000 rows). Rewrite of the
 * 7-column index of a churned table, medians of 3 (2 at 3,000,000), wall ms with 0 / 2 / 4 workers, index MB with 0 / 2: 300,000 rows (7.3 MB) 458 / 368 / 398; 500,000
 * (10.7) 872 / 746 / 815; 700,000 (14.6) 855 / 457 / 424; 1,000,000 (20.8) 965 / 623 / 631; 3,000,000 (62.5) 2,985 / 1,219 / 1,076. The gain in wall time is worth what the
 * peers cost (the weighted net crosses zero) from 12 MB of index: between 500,000 and 700,000 rows.
 */
#define MERGE_PAR_BYTES ((uint64) 12 << 20)

/* the input from which a merge outside a build is made by workers (under it one segment is the end state) */
uint64
maint_merge_par_bytes(void)
{
#ifdef SIFT_TESTING
	return (uint64) sift_test_col_merge_par_kb * 1024;
#else
	return MERGE_PAR_BYTES;
#endif
}

/* by the lowest key, the segments of one in the order they have */
static int
cmp_klo(const void *x, const void *y, void *arg)
{
	const RewriteView *v = arg;
	int			a = *(const int *) x,
				b = *(const int *) y;

	return v->klo[a] != v->klo[b] ? SIFT_CMP3(v->klo[a], v->klo[b]) : SIFT_CMP3(a, b);
}

/*
 * One window of the rewrite of a key-cut index in partitions: the segment with the lowest key among those whose key range overlaps another's, and the ones
 * that overlap what the window covers so far, in the order of their lowest key, until they hold maint_pass_limit() bytes (at least two). The window is cut
 * into partitions that do not overlap, so the overlap over the key falls wherever two of its segments met and the steps end; the segments outside it are
 * as they were, and a crash between two steps leaves the index of the step before. Overlays are windows too: an overlay holds rows of every key, so it meets
 * the segments one window at a time and what it holds outside a window stays an overlay for the next. False: nothing overlaps.
 */
static bool
pick_key_window(const RewriteView *v, bool *take)
{
	int		   *order = palloc(Max(v->n, 1) * sizeof(int));
	int			n = 0,
				taken = 0;
	uint64		bytes = 0,
				limit = maint_pass_limit();
	int64		hi = PG_INT64_MIN;

	for (int i = 0; i < v->n; i++)
	{
		if (maint_key_meets(v, i))
			order[n++] = i;
	}
	qsort_arg(order, n, sizeof(int), cmp_klo, (void *) v);
	for (int k = 0; k < n; k++)
	{
		int			i = order[k];

		if (taken > 0 && (v->klo[i] >= hi || (taken >= 2 && bytes >= limit)))
			break;
		take[i] = true;
		bytes += v->imm[i].bytes;
		taken++;
		hi = Max(hi, v->khi[i]);
	}
	pfree(order);
	return taken > 0;
}

/*
 * The segments one step of the rewrite (SIFT_GOAL_REWRITE) replaces, in sel. With no partitions (maint_part_kb 0) all of them. Else, in
 * this order: the overlays together into one segment, when there are several or one has a dead row (cheap, and cut into partitions they would be overlays
 * again); when the units listed per superblock covered ask for it and one overlay is left, that overlay, the segments that hold a unit of a superblock
 * it holds and the dirty partitions, cut into partitions (an overlay over every partition is the rewrite of the index, once); else the partition the most of
 * with most units that hold a dead row, alone, so that the step costs a partition and the space it needs is one. Each step
 * leaves nothing of what it picked for the next one, so the steps end. cut: the output is cut into partitions.
 */
int
maint_pick_rewrite(Relation index, const SiftDirSnapshot *snap, SiftSegEntry *sel, bool *cut, bool *paced, RollStep *rs)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift_col rewrite pick", ALLOCSET_SMALL_SIZES);
	RewriteView *v;
	bool	   *take,
			   *dirty_part;
	int			nsel = 0,
				nover = 0,
				over = 0,
				worst = -1;
	uint64		worst_share = 0,
				listed = 0;
	bool		dirty_over = false,
				refresh = false,
				work = false,
				keyed = sift_col_is_index(index) && sift_col_key_cut(sift_col_rel(index));

	maint_use_partitions(index, snap);
	v = maint_view_open(index, snap, cx);
	take = MemoryContextAllocZero(cx, Max(v->n, 1) * sizeof(bool));
	dirty_part = MemoryContextAllocZero(cx, Max(v->n, 1) * sizeof(bool));
	rs->bounded = palloc0(Max(v->n, 1) * sizeof(bool));
	/*
	 * The units of a key-cut index are numbered by the sequence of the key, so the superblocks two segments hold in common say nothing of their rows
	 * (every segment starts at unit 0): its rewrite is of every segment, cut into partitions, which are what the VACUUM space step moves. It is done
	 * when no segment holds a dead row and at most one is an overlay (under half a partition: the short end of the last rewrite).
	 */
	*cut = keyed && maint_part_kb > 0;
	for (int i = 0; i < v->n; i++)
	{
		uint32		d = v->stale[i] ? v->seg[i]->nsb : (v->imm[i].flags & SIFT_SEG_DIRTY) ? maint_dirty_units(v->seg[i]) : 0;

		listed += v->seg[i]->nsb;
		if (maint_part_kb == 0)
			take[i] = true;
		else if (keyed)
		{
			work |= (v->imm[i].flags & SIFT_SEG_DIRTY) != 0 || v->stale[i];
			nover += !maint_is_partition(&v->imm[i]);
		}
		else if (v->over[i])
		{
			nover++;
			over = i;
			dirty_over |= d > 0;
		}
		else if (d > 0)
		{
			dirty_part[i] = true;
			if ((uint64) d * 1000 / v->seg[i]->nsb > worst_share)
			{
				worst = i;
				worst_share = (uint64) d * 1000 / v->seg[i]->nsb;
			}
		}
	}
	if (keyed)
	{
		OverlayEv	ev;
		bool		rolling = !maint_overlay_asked && maint_part_kb > 0 && !maint_after_build && v->np >= 2 && (work || maint_pass_gen != 0);

		if (rolling)
			rs->on = maint_roll_pick(v, take, rs);
		else if (maint_overlay_asked)
		{
			/* the overlays alone, whatever else holds a dead row or has no cut, and nothing after them: the pass ends when they are one (the rule asks again when the next ones pile up) */
			memset(take, false, v->n);
			if (maint_overlay_set(index, v, take, &ev))
				*cut = false;
		}
		else if (work)
			memset(take, true, v->n);
		else if (maint_part_kb > 0 && !maint_after_build)
			*paced = pick_key_window(v, take);
		else if (nover >= 2)
			memset(take, true, v->n);
	}
	else if (nover >= 2 || dirty_over)
		memcpy(take, v->over, v->n);
	else if (nover == 1 && (double) listed >= sift_col_auto_merge_fragmentation * (double) sift_cseg_dir_units(snap))
	{
		for (int i = 0; i < v->n; i++)
			take[i] = i == over || dirty_part[i] || maint_share_superblock(&v->span[i], &v->span[over], 0);
		*cut = true;
	}
	else if (worst >= 0)
		take[worst] = *cut = true;
	for (int i = 0; i < v->n; i++)
		if (take[i])
		{
			rs->bounded[nsel] = v->part[i] < 0 && rs->on;
			sel[nsel++] = v->imm[i];
			refresh |= v->stale[i];
		}
	/* overlays that a merge wrote as many as it read are the cuts of its writer, which it writes again as they are */
	if (maint_part_kb > 0 && !keyed && nsel > 1 && !dirty_over && !refresh && maint_merge_settled(index, sel, nsel))
		nsel = 0;
	/* without partitions the end state of an index is segments no dead row and no unit in common keep apart that a merge writes again as they are: the slices of a merge by workers, the cuts of a writer */
	if (maint_part_kb == 0 && nsel > 1 && nsel == v->n)
	{
		uint64		bytes = 0;
		bool		apart;

		for (int i = 0; i < nsel; i++)
			bytes += sel[i].bytes;
		apart = maint_merge_settled(index, sel, nsel) || bytes >= maint_merge_par_bytes();
		for (int i = 0; i < v->n && apart; i++)
			apart = !(v->imm[i].flags & SIFT_SEG_DIRTY);
		apart = apart && spans_apart(v->span, v->n, 1);
		if (apart && !refresh)
			nsel = 0;
	}
	for (int i = 0; i < v->n; i++)
		sift_cseg_close(v->seg[i]);
	MemoryContextDelete(cx);
	/* one clean segment is the end state (and segments no unit is in two of, above); a step of the rolling rewrite is a partition, clean or not */
	if (rs->on)
		return nsel;
	return nsel > 1 || (nsel == 1 && ((sel[0].flags & SIFT_SEG_DIRTY) || refresh)) ? nsel : 0;
}
