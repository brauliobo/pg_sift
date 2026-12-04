/*
 * col/f2/vac_sparse.c - hoisted global sparse VACUUM discovery and hash-bucket ordered SEC_TID_HASH probing (vac_sparse.h)
 */
#include "postgres.h"

#include "miscadmin.h"

#include "col/f2/vac_sparse.h"
#include "col/f2/tid/hash.h"
#include "core/cmp.h"
#include "core/damage.h"
#include "core/memtrack.h"

#define SIFT_SPARSE_VACUUM_BLOCKS	250000
#define SIFT_SPARSE_DIRTY_SHARE		16
#define SIFT_SPARSE_HASH_BATCH		16384
#define SIFT_SPARSE_SLOT_WINDOW		(16u << 20)
#define SIFT_SPARSE_DENSITY_WARMUP	32

/* After the warm-up blocks, whether the dead TIDs found so far, projected over every dirty block, overflow max_dead: the sparse path gives up before it probes the rest */
static bool
sparse_too_dense(int ndead, int scanned, int ndirty, int max_dead)
{
	return scanned >= SIFT_SPARSE_DENSITY_WARMUP && (int64) ndead * ndirty > (int64) max_dead * scanned;
}

static bool
sparse_has_tid(const uint64 *tids, int ntids, uint64 tid)
{
	int			a = 0,
				b = ntids;

	while (a < b)
	{
		int			mid = a + ((b - a) >> 1);

		if (tids[mid] == tid)
			return true;
		if (tids[mid] < tid)
			a = mid + 1;
		else
			b = mid;
	}
	return false;
}

void
sift_vac_sparse_range(const uint64 *tids, int ntids, uint64 lo, uint64 hi, int *from, int *to)
{
	int			a = 0,
				b = ntids;

	while (a < b)
	{
		int			mid = a + ((b - a) >> 1);

		if (tids[mid] < lo)
			a = mid + 1;
		else
			b = mid;
	}
	*from = a;
	b = ntids;
	while (a < b)
	{
		int			mid = a + ((b - a) >> 1);

		if (tids[mid] <= hi)
			a = mid + 1;
		else
			b = mid;
	}
	*to = a;
}

bool
sift_vac_sparse_collect(const SiftVmDirtySet *vm, IndexBulkDeleteCallback callback, void *callback_state,
						uint64 **out_tids, int *out_ntids)
{
	Size		dirty_budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1);
	int			max_dirty = (int) Min((Size) SIFT_SPARSE_VACUUM_BLOCKS,
									  Min((Size) vm->nheap_blocks / SIFT_SPARSE_DIRTY_SHARE, Max(64, dirty_budget / sizeof(BlockNumber))));
	BlockNumber *dirty_blks;
	int			ndirty;
	Size		dead_budget;
	int			max_dead,
				cap,
				ndead = 0;
	uint64	   *dead_tids;
	bool		ok = true;

	*out_tids = NULL;
	*out_ntids = 0;
	if (vm->all_dirty || vm->nheap_blocks == 0)
		return false;
	/* check-memory: allow bounded to SIFT_SPARSE_VACUUM_BLOCKS and maint_mem / 8 */
	dirty_blks = MemoryContextAlloc(CurrentMemoryContext, (Size) max_dirty * sizeof(BlockNumber));
	ndirty = sift_vm_dirty_collect(vm, 0, vm->nheap_blocks - 1, dirty_blks, max_dirty);
	if (ndirty < 0)
	{
		pfree(dirty_blks);
		return false;
	}
	if (ndirty == 0)
	{
		pfree(dirty_blks);
		return true;
	}
	dead_budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 4, 1);
	max_dead = (int) Max(64, Min(dead_budget / sizeof(uint64), (Size) MaxAllocSize / sizeof(uint64)));
	cap = Min(Max(64, ndirty * 4), max_dead);
	/* check-memory: allow bounded by maint_mem / 4 */
	dead_tids = MemoryContextAlloc(CurrentMemoryContext, (Size) cap * sizeof(uint64));
	for (int b = 0; b < ndirty && ok; b++)
	{
		CHECK_FOR_INTERRUPTS();
		if (sparse_too_dense(ndead, b, ndirty, max_dead))
		{
			ok = false;
			break;
		}
		for (OffsetNumber off = FirstOffsetNumber; off <= MaxHeapTuplesPerPage; off++)
		{
			ItemPointerData ip;

			ItemPointerSet(&ip, dirty_blks[b], off);
			if (!callback(&ip, callback_state))
				continue;
			if (ndead == cap)
			{
				if (cap >= max_dead)
				{
					ok = false;
					break;
				}
				cap = (int) Min((int64) cap * 2, (int64) max_dead);
				/* check-memory: allow bounded by maint_mem / 4 */
				dead_tids = repalloc(dead_tids, (Size) cap * sizeof(uint64));
			}
			dead_tids[ndead++] = sift_f2_tid(&ip);
		}
	}
	pfree(dirty_blks);
	if (!ok)
	{
		pfree(dead_tids);
		return false;
	}
	*out_tids = dead_tids;
	*out_ntids = ndead;
	return true;
}

void
sift_vac_sparse_remaps(Relation rel, const SiftPartitionEntry *e, const SiftPartDesc *d,
					   const SiftCdRemapMap *rm, const uint64 *sparse_tids, int sparse_ntids,
					   SiftSparseRecordFn record, void *arg)
{
	SiftDv	   *dv = NULL;
	bool		dv_loaded = false;
	SiftDvCursor cur = {0};
	uint32		cur_granule = UINT32_MAX;

	if (rm == NULL || sparse_ntids == 0)
		return;
	for (int i = 0; i < rm->n; i++)
	{
		const SiftCdRemap *m = &rm->slot[i];

		if (m->part_gen != d->part_gen || !sparse_has_tid(sparse_tids, sparse_ntids, m->new_tid))
			continue;
		if (!dv_loaded)
		{
			if (d->dv_blk != InvalidBlockNumber)
			{
				SiftPart   *part = sift_part_open_desc(rel, d, (uint32) e->part_id);
				SiftGranuleDesc *dir = sift_part_granule_dir(rel, part);
				uint16	   *grows = palloc(Max(part->hdr.ngranules, 1) * sizeof(uint16));

				for (uint32 g = 0; g < part->hdr.ngranules; g++)
					grows[g] = dir[g].nrows;
				dv = sift_dv_read_unaborted(rel, d, (uint32) e->part_id, grows);
			}
			dv_loaded = true;
		}
		if (m->granule_id != cur_granule)
		{
			sift_dv_cursor_init(&cur, dv != NULL ? sift_dv_granule(dv, m->granule_id) : NULL);
			cur_granule = m->granule_id;
		}
		if (sift_dv_cursor_find(&cur, m->row) == NULL)
			record(arg, (SiftPendDelRec) {.tid = m->new_tid,.xmax = InvalidTransactionId});
	}
}

bool
sift_vac_sparse_granule_hits(const SiftCdRemapMap *rm, const SiftVmDirtySet *vm, const SiftPartDesc *d,
							 const SiftTidIndexEntry *t, uint32 g, const uint64 *part_tids, int npart_tids)
{
	int			from,
				to;

	if (t == NULL)
		return true;
	if (rm != NULL && sift_cd_remap_granule_in_dirty(rm, d->part_gen, g, vm))
		return true;
	if (npart_tids == 0)
		return false;
	sift_vac_sparse_range(part_tids, npart_tids, t->tid_min, t->tid_max, &from, &to);
	for (int k = from; k < to; k++)
		if ((t->blk_bloom & sift_tid_block_bit(part_tids[k])) != 0)
			return true;
	return false;
}

typedef struct HashCand
{
	uint32		bucket;
	uint16		fp;
	uint64		tid;
} HashCand;

static inline bool
hash_cand_less(const HashCand *a, const HashCand *b)
{
	if (a->bucket != b->bucket)
		return a->bucket < b->bucket;
	return a->tid < b->tid;
}

SIFT_DEFINE_SORT(sort_hash_cands, HashCand, hash_cand_less)

typedef struct HashVerify
{
	uint32		granule;
	uint32		row;
	uint64		tid;
} HashVerify;

static inline bool
hash_verify_less(const HashVerify *a, const HashVerify *b)
{
	if (a->granule != b->granule)
		return a->granule < b->granule;
	if (a->row != b->row)
		return a->row < b->row;
	return a->tid < b->tid;
}

SIFT_DEFINE_SORT(sort_hash_verify, HashVerify, hash_verify_less)

static void
read_sec_ranges(Relation rel, const SiftPart *part, const SiftSecDirEntry *se, SiftByteRange *ranges, int n, char *dst)
{
	if (n <= 0)
		return;
	if ((se->flags & SIFT_SEC_FLAG_INLINE) != 0)
	{
		for (int i = 0; i < n; i++)
			memcpy(dst + ranges[i].dst_off, part->inline_payload + ranges[i].off, ranges[i].len);
		return;
	}
	sift_part_read_ranges(rel, part, ranges, n, dst, SIFT_IOS_MAINT_SEQ);
}

void
sift_vac_sparse_probe_hash(Relation rel, const SiftPart *part, const SiftPartDesc *d, const SiftGranuleDesc *dir,
						   const SiftDv *dv, const SiftCdRemapMap *rm, const uint64 *tids, int ntids,
						   SiftSparseRecordFn record, void *arg, uint64 *probes_done)
{
	const SiftSecDirEntry *se = sift_part_section(part, SEC_TID_HASH);
	const SiftTidHashHdr hdr = sift_tid_hash_read_header(rel, part, se, d->nrows);
	const uint64 slot_bytes = sift_tid_hash_slot_bytes(hdr.version);
	const uint64 entries_at = sizeof(hdr) + ((UINT64_C(1) << hdr.log2_buckets) + 1) * sizeof(uint32);

	for (int w0 = 0; w0 < ntids; w0 += SIFT_SPARSE_HASH_BATCH)
	{
		int			wn = Min(ntids - w0, SIFT_SPARSE_HASH_BATCH);
		/* check-memory: allow bounded to SIFT_SPARSE_HASH_BATCH */
		HashCand   *cands = palloc((Size) wn * sizeof(HashCand));
		int		   *uc_from = palloc((Size) wn * sizeof(int));
		int		   *uc_to = palloc((Size) wn * sizeof(int));
		SiftByteRange *branges = palloc((Size) wn * sizeof(SiftByteRange));
		uint32	   *spans;
		int			nu = 0;
		HashVerify *vfy = NULL;
		int			nvfy = 0,
					vcap = 0;

		for (int i = 0; i < wn; i++)
		{
			cands[i] = (HashCand) {
				.bucket = sift_tid_hash_bucket(tids[w0 + i], hdr.log2_buckets),
				.fp = sift_tid_hash_fp(tids[w0 + i]),
				.tid = tids[w0 + i],
			};
		}
		sort_hash_cands(cands, (size_t) wn);
		if (probes_done != NULL)
			*probes_done += (uint64) wn;
		for (int i = 0, end; i < wn; i = end)
		{
			uint32		b = cands[i].bucket;

			for (end = i + 1; end < wn && cands[end].bucket == b; end++)
				;
			uc_from[nu] = i;
			uc_to[nu] = end;
			branges[nu] = (SiftByteRange) {
				.off = se->off + sizeof(hdr) + (uint64) b * sizeof(uint32),
				.len = 2 * sizeof(uint32),
				.dst_off = (uint32) nu * 2 * sizeof(uint32),
			};
			nu++;
		}
		/* check-memory: allow bounded to SIFT_SPARSE_HASH_BATCH */
		spans = palloc((Size) nu * 2 * sizeof(uint32));
		read_sec_ranges(rel, part, se, branges, nu, (char *) spans);

		for (int u0 = 0; u0 < nu;)
		{
			int			u1 = u0;
			int			nnon = 0;
			Size		total_slot_bytes = 0;
			SiftByteRange *sranges;
			uint32	   *soff;
			char	   *raw;

			while (u1 < nu)
			{
				uint32		s0 = spans[2 * u1],
							s1 = spans[2 * u1 + 1];
				Size		bytes;

				if (s0 > s1 || s1 > d->nrows)
					SIFT_DAMAGE_DATA(rel, errmsg("sift: an address hash directory has a bucket past its entries"));
				bytes = (Size) (s1 - s0) * slot_bytes;
				if (nnon > 0 && total_slot_bytes + bytes > SIFT_SPARSE_SLOT_WINDOW)
					break;
				total_slot_bytes += bytes;
				if (s1 > s0)
					nnon++;
				u1++;
			}
			if (nnon == 0)
			{
				u0 = u1;
				continue;
			}
			/* check-memory: allow bounded to SIFT_SPARSE_HASH_BATCH */
			sranges = palloc((Size) (u1 - u0) * sizeof(SiftByteRange));
			/* check-memory: allow bounded to SIFT_SPARSE_HASH_BATCH */
			soff = palloc((Size) (u1 - u0) * sizeof(uint32));
			/* check-memory: allow bounded to SIFT_SPARSE_SLOT_WINDOW */
			raw = palloc(Max(total_slot_bytes, 1));
			total_slot_bytes = 0;
			nnon = 0;
			for (int u = u0; u < u1; u++)
			{
				uint32		s0 = spans[2 * u],
							s1 = spans[2 * u + 1];

				if (s1 == s0)
					continue;
				soff[u - u0] = (uint32) total_slot_bytes;
				sranges[nnon++] = (SiftByteRange) {
					.off = se->off + entries_at + (uint64) s0 * slot_bytes,
					.len = (uint32) ((uint64) (s1 - s0) * slot_bytes),
					.dst_off = (uint32) total_slot_bytes,
				};
				total_slot_bytes += (Size) (s1 - s0) * slot_bytes;
			}
			read_sec_ranges(rel, part, se, sranges, nnon, raw);
			for (int u = u0; u < u1; u++)
			{
				uint32		s0 = spans[2 * u],
							s1 = spans[2 * u + 1],
							cnt = s1 - s0;
				const char *braw;

				if (cnt == 0)
					continue;
				braw = raw + soff[u - u0];
				for (int ci = uc_from[u]; ci < uc_to[u]; ci++)
				{
					uint16		fp = cands[ci].fp;
					uint64		tid = cands[ci].tid;

					for (uint32 k = 0; k < cnt; k++)
					{
						uint32		g,
									row_idx;

						if (hdr.version == SIFT_TID_HASH_VER_V3)
						{
							const SiftTidHashSlotV3 *sl = (const SiftTidHashSlotV3 *) braw + k;

							if (sl->fp16 != fp)
								continue;
							g = sl->granule_id;
							row_idx = sl->row_idx;
						}
						else if (hdr.version == SIFT_TID_HASH_VER_V2)
						{
							const SiftTidHashSlotV2 *sl = (const SiftTidHashSlotV2 *) braw + k;

							if (sl->fp16 != fp)
								continue;
							g = sl->granule_id;
							row_idx = sl->row_idx;
						}
						else
						{
							uint32		v1;

							memcpy(&v1, braw + (Size) k * sizeof(uint32), sizeof(uint32));
							g = v1 >> SIFT_TID_HASH_ROW_BITS;
							row_idx = SIFT_TID_HASH_NO_ROW;
						}
						if (g >= part->hdr.ngranules || (row_idx != SIFT_TID_HASH_NO_ROW && row_idx >= d->nrows))
							SIFT_DAMAGE_DATA(rel, errmsg("sift: an address hash directory names a row that its part does not have"));
						if (row_idx != SIFT_TID_HASH_NO_ROW)
						{
							uint32		row = row_idx - dir[g].row_base;
							const SiftDvGran *dg;
							bool		dead;

							if (row >= dir[g].nrows)
								SIFT_DAMAGE_DATA(rel, errmsg("sift: an address hash entry names a row outside its granule"));
							dg = dv != NULL ? sift_dv_granule(dv, g) : NULL;
							/* check-complexity: allow bsearch-in-seq-loop: the rows of a hash bucket are in hash order */
							if (dg != NULL && sift_dv_find(dg, (uint16) row, &dead) != NULL)
								continue;
							if (rm != NULL && sift_cd_remap_supersedes(rm, d->part_gen, g, (uint16) row, tid))
								continue;
							row_idx = row;
						}
						if (nvfy == vcap)
						{
							vcap = Max(64, vcap * 2);
							/* check-memory: allow bounded by candidate dead TIDs in batch */
							vfy = vfy != NULL ? repalloc(vfy, (Size) vcap * sizeof(HashVerify))
								: palloc((Size) vcap * sizeof(HashVerify));
						}
						vfy[nvfy++] = (HashVerify) {.granule = g,.row = row_idx,.tid = tid};
					}
				}
			}
			pfree(raw);
			pfree(soff);
			pfree(sranges);
			u0 = u1;
		}
		if (nvfy > 0)
		{
			sort_hash_verify(vfy, (size_t) nvfy);
			for (int g0 = 0, g1; g0 < nvfy; g0 = g1)
			{
				uint32		g = vfy[g0].granule;
				uint64	   *gtids;
				const SiftDvGran *dg = dv != NULL ? sift_dv_granule(dv, g) : NULL;

				for (g1 = g0 + 1; g1 < nvfy && vfy[g1].granule == g; g1++)
					;
				gtids = sift_part_read_tids(rel, part, dir, g);
				for (int j = g0; j < g1; j++)
				{
					if (j > g0 && vfy[j].tid == vfy[j - 1].tid && vfy[j].row == vfy[j - 1].row)
						continue;
					if (vfy[j].row == SIFT_TID_HASH_NO_ROW)
					{
						SiftDvCursor rc;

						sift_dv_cursor_init(&rc, dg);
						for (uint16 r = 0; r < dir[g].nrows; r++)
						{
							if (gtids[r] != vfy[j].tid)
								continue;
							if (sift_dv_cursor_find(&rc, r) == NULL && (rm == NULL || !sift_cd_remap_supersedes(rm, d->part_gen, g, r, vfy[j].tid)))
								record(arg, (SiftPendDelRec) {.tid = vfy[j].tid,.xmax = InvalidTransactionId});
						}
					}
					else if (gtids[vfy[j].row] == vfy[j].tid)
						record(arg, (SiftPendDelRec) {.tid = vfy[j].tid,.xmax = InvalidTransactionId});
				}
				pfree(gtids);
			}
		}
		if (vfy != NULL)
			pfree(vfy);
		pfree(spans);
		pfree(branges);
		pfree(uc_to);
		pfree(uc_from);
		pfree(cands);
	}
}
