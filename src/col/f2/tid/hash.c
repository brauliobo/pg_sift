/*
 * col/f2/tid/hash.c - the address hash directory of a part of a sift_table (f2_tid_hash.h)
 *
 * check-memory: allow-allocs every array here follows the rows of one part, which are bounded by the build buffer, not the rows of the table
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/tid/hash.h"
#include "core/damage.h"

#ifdef SIFT_TESTING
#include "fmgr.h"
#include "funcapi.h"
#include "utils/builtins.h"

static uint64 lookups,
			granules;

PG_FUNCTION_INFO_V1(sift_test_f2_tid_hash_stats);

/* (reset): the lookups of an address through the hash directory since the last reset, and the granules they named, as "lookups granules" */
Datum
sift_test_f2_tid_hash_stats(PG_FUNCTION_ARGS)
{
	char	   *s = psprintf("%llu %llu", (unsigned long long) lookups, (unsigned long long) granules);

	if (PG_GETARG_BOOL(0))
		lookups = granules = 0;
	PG_RETURN_TEXT_P(cstring_to_text(s));
}
#endif

SiftTidHashHdr *
sift_tid_hash_alloc(uint64 nrows, uint32 ng, bool rpack, uint64 *len)
{
	uint32		log2_buckets = Min(30U, sift_tid_hash_log2(nrows, SIFT_TID_HASH_V2_LOAD)),
				nb = UINT32_C(1) << log2_buckets;
	Size		start_bytes = ((Size) nb + 1) * sizeof(uint32);
	const bool	v3 = ng > UINT16_MAX + 1;
	Size		slot_bytes = v3 ? sizeof(SiftTidHashSlotV3) : sizeof(SiftTidHashSlotV2);
	SiftTidHashHdr *hdr;

	*len = sizeof(*hdr) + start_bytes + nrows * slot_bytes;
	/* check-memory: allow the address section of one part, bounded by the build or compaction batch */
	hdr = MemoryContextAllocHuge(CurrentMemoryContext, *len);
	*hdr = (SiftTidHashHdr) {SIFT_TID_HASH_MAGIC, v3 ? SIFT_TID_HASH_VER_V3 : SIFT_TID_HASH_VER_V2, rpack ? SIFT_TID_HASH_FLAG_RPACK : 0, log2_buckets, (uint32) nrows};
	memset(hdr + 1, 0, start_bytes);
	return hdr;
}

char *
sift_tid_hash_build(const SiftRows *rows, uint16 level, const int *gstart, int ng, bool rpack, uint64 *len)
{
	SiftTidHashHdr *hdr;
	uint32		nb;
	uint32	   *start;

	if (level == 0 || (rows->nsort == 0 && !rpack) || rows->ncol_ids == 0 || rows->nrows < SIFT_TID_HASH_MIN_ROWS ||
		ng <= 0 || (uint64) rows->nrows > UINT32_MAX)
		return NULL;
	hdr = sift_tid_hash_alloc(rows->nrows, (uint32) ng, rpack, len);
	nb = UINT32_C(1) << hdr->log2_buckets;
	start = (uint32 *) (hdr + 1);
	for (int r = 0; r < rows->nrows; r++)
		start[sift_tid_hash_bucket(rows->tid[r], hdr->log2_buckets) + 1]++;
	for (uint32 b = 0; b < nb; b++)
		start[b + 1] += start[b];
	if (hdr->version == SIFT_TID_HASH_VER_V3)
	{
		SiftTidHashSlotV3 *slots = (SiftTidHashSlotV3 *) (start + nb + 1);

		for (int g = 0; g < ng; g++)
			for (int r = gstart[g]; r < gstart[g + 1]; r++)
				slots[start[sift_tid_hash_bucket(rows->tid[r], hdr->log2_buckets)]++] =
					(SiftTidHashSlotV3) {(uint32) r, (uint32) g, sift_tid_hash_fp(rows->tid[r]), 0};
	}
	else
	{
		SiftTidHashSlotV2 *slots = (SiftTidHashSlotV2 *) (start + nb + 1);

		for (int g = 0; g < ng; g++)
			for (int r = gstart[g]; r < gstart[g + 1]; r++)
				slots[start[sift_tid_hash_bucket(rows->tid[r], hdr->log2_buckets)]++] =
					(SiftTidHashSlotV2) {(uint32) r, sift_tid_hash_fp(rows->tid[r]), (uint16) g};
	}
	sift_tid_hash_restore_offsets(start, nb);
	return (char *) hdr;
}

void
sift_tid_hash_build_begin(SiftTidHashBuild *b, uint64 nrows, uint32 ng, uint64 *len)
{
	b->hdr = sift_tid_hash_alloc(nrows, ng, false, len);
	/* check-memory: allow single-pass bucket/fp staging for one output part */
	b->bkt = MemoryContextAllocHuge(CurrentMemoryContext, Max(nrows, 1) * sizeof(uint32));
	/* check-memory: allow single-pass bucket/fp staging for one output part */
	b->fp = MemoryContextAllocHuge(CurrentMemoryContext, Max(nrows, 1) * sizeof(uint16));
	b->pos = 0;
}

void
sift_tid_hash_build_add(SiftTidHashBuild *b, const uint64 *tids, uint32 n)
{
	uint32	   *start = (uint32 *) (b->hdr + 1);

	for (uint32 r = 0; r < n; r++, b->pos++)
	{
		b->bkt[b->pos] = sift_tid_hash_bucket(tids[r], b->hdr->log2_buckets);
		b->fp[b->pos] = sift_tid_hash_fp(tids[r]);
		start[b->bkt[b->pos] + 1]++;
	}
}

char *
sift_tid_hash_build_end(SiftTidHashBuild *b, const SiftGranuleDesc *dir, uint32 ng)
{
	uint32		nb = UINT32_C(1) << b->hdr->log2_buckets;
	uint32	   *start = (uint32 *) (b->hdr + 1);

	for (uint32 k = 0; k < nb; k++)
		start[k + 1] += start[k];
	if (b->hdr->version == SIFT_TID_HASH_VER_V3)
	{
		SiftTidHashSlotV3 *slots = (SiftTidHashSlotV3 *) (start + nb + 1);

		for (uint32 g = 0; g < ng; g++)
			for (uint64 p = dir[g].row_base; p < dir[g].row_base + dir[g].nrows; p++)
				slots[start[b->bkt[p]]++] = (SiftTidHashSlotV3) {(uint32) p, g, b->fp[p], 0};
	}
	else
	{
		SiftTidHashSlotV2 *slots = (SiftTidHashSlotV2 *) (start + nb + 1);

		for (uint32 g = 0; g < ng; g++)
			for (uint64 p = dir[g].row_base; p < dir[g].row_base + dir[g].nrows; p++)
				slots[start[b->bkt[p]]++] = (SiftTidHashSlotV2) {(uint32) p, b->fp[p], (uint16) g};
	}
	pfree(b->bkt);
	pfree(b->fp);
	sift_tid_hash_restore_offsets(start, nb);
	return (char *) b->hdr;
}

uint64
sift_tid_hash_slot_bytes(uint16 version)
{
	return version == SIFT_TID_HASH_VER_V3 ? sizeof(SiftTidHashSlotV3) :
		version == SIFT_TID_HASH_VER_V2 ? sizeof(SiftTidHashSlotV2) : sizeof(uint32);
}

SiftTidHashHdr
sift_tid_hash_read_header(Relation rel, const SiftPart *part, const SiftSecDirEntry *se, uint64 nrows)
{
	SiftTidHashHdr hdr;
	uint64		slot_bytes;

	if (se == NULL)
		SIFT_DAMAGE_DATA(rel, errmsg("sift: a part lacks its address hash directory"));
	sift_part_read_section_bytes(rel, part, se, 0, sizeof(hdr), &hdr);
	slot_bytes = sift_tid_hash_slot_bytes(hdr.version);
	if (hdr.magic != SIFT_TID_HASH_MAGIC ||
		(hdr.version != SIFT_TID_HASH_VER_V1 && hdr.version != SIFT_TID_HASH_VER_V2 && hdr.version != SIFT_TID_HASH_VER_V3) ||
		hdr.nrows != nrows || hdr.log2_buckets == 0 || hdr.log2_buckets > 30 ||
		se->len != sizeof(hdr) + ((UINT64_C(1) << hdr.log2_buckets) + 1) * sizeof(uint32) + nrows * slot_bytes)
		SIFT_DAMAGE_DATA(rel, errmsg("sift: an address hash directory is not the size of its part"));
	return hdr;
}

static int
hits_v1(const uint32 *ref, uint32 n, SiftTidHashHit *hits)
{
	int			k = 0;

	for (uint32 i = 0; i < n; i++)
		if (k == 0 || hits[k - 1].granule_id != ref[i] >> SIFT_TID_HASH_ROW_BITS)
			hits[k++] = (SiftTidHashHit) {SIFT_TID_HASH_NO_ROW, ref[i] >> SIFT_TID_HASH_ROW_BITS};
	return k;
}

static int
hits_v2(const SiftTidHashSlotV2 *slots, uint32 n, uint16 fp, SiftTidHashHit *hits)
{
	int			k = 0;

	for (uint32 i = 0; i < n; i++)
		if (slots[i].fp16 == fp)
			hits[k++] = (SiftTidHashHit) {slots[i].row_idx, slots[i].granule_id};
	return k;
}

static int
hits_v3(const SiftTidHashSlotV3 *slots, uint32 n, uint16 fp, SiftTidHashHit *hits)
{
	int			k = 0;

	for (uint32 i = 0; i < n; i++)
		if (slots[i].fp16 == fp)
			hits[k++] = (SiftTidHashHit) {slots[i].row_idx, slots[i].granule_id};
	return k;
}

#define CHECK_CHUNK		2048

/* The whole directory: its buckets start at 0, never descend and end at the rows of the part, and every entry names a granule and a row of the part */
void
sift_tid_hash_check(Relation rel, const SiftPart *part, uint64 nrows)
{
	const SiftSecDirEntry *se = sift_part_section(part, SEC_TID_HASH);
	const SiftTidHashHdr hdr = sift_tid_hash_read_header(rel, part, se, nrows);
	const uint64 slot_bytes = sift_tid_hash_slot_bytes(hdr.version);
	const uint64 nb = UINT64_C(1) << hdr.log2_buckets,
				entries_at = sizeof(hdr) + (nb + 1) * sizeof(uint32);
	uint32		starts[CHECK_CHUNK],
				prev = 0;
	SiftTidHashSlotV3 slots[CHECK_CHUNK];
	const SiftTidHashSlotV2 *slots2 = (const SiftTidHashSlotV2 *) slots;
	const uint32 *slots1 = (const uint32 *) slots;

	for (uint64 at = 0; at < nb + 1; at += CHECK_CHUNK)
	{
		const uint64 n = Min(CHECK_CHUNK, nb + 1 - at);

		sift_part_read_section_bytes(rel, part, se, sizeof(hdr) + at * sizeof(uint32), n * sizeof(uint32), starts);
		for (uint64 i = 0; i < n; i++)
		{
			if (starts[i] < prev || starts[i] > nrows || (at + i == 0 && starts[i] != 0))
				SIFT_DAMAGE_DATA(rel, errmsg("sift: an address hash directory has buckets that do not follow one another"));
			prev = starts[i];
		}
	}
	if (prev != nrows)
		SIFT_DAMAGE_DATA(rel, errmsg("sift: an address hash directory holds %u entries for the %llu rows of its part", prev, (unsigned long long) nrows));
	for (uint64 at = 0; at < nrows; at += CHECK_CHUNK)
	{
		const uint64 n = Min(CHECK_CHUNK, nrows - at);

		CHECK_FOR_INTERRUPTS();
		sift_part_read_section_bytes(rel, part, se, entries_at + at * slot_bytes, n * slot_bytes, slots);
		for (uint64 i = 0; i < n; i++)
		{
			const uint32 granule = hdr.version == SIFT_TID_HASH_VER_V3 ? slots[i].granule_id :
				hdr.version == SIFT_TID_HASH_VER_V2 ? slots2[i].granule_id : slots1[i] >> SIFT_TID_HASH_ROW_BITS;
			const uint32 row_idx = hdr.version == SIFT_TID_HASH_VER_V3 ? slots[i].row_idx : slots2[i].row_idx;

			if (granule >= part->hdr.ngranules || (hdr.version != SIFT_TID_HASH_VER_V1 && row_idx >= nrows) ||
				(hdr.version == SIFT_TID_HASH_VER_V3 && slots[i].pad != 0))
				SIFT_DAMAGE_DATA(rel, errmsg("sift: an address hash directory names a row that its part does not have"));
		}
	}
}

int
sift_tid_hash_find(Relation rel, const SiftPart *part, uint64 nrows, uint64 tid, SiftTidHashHdr *cached, SiftTidHashHit **hits)
{
	const SiftSecDirEntry *se = sift_part_section(part, SEC_TID_HASH);
	const SiftTidHashHdr hdr = cached != NULL && cached->magic == SIFT_TID_HASH_MAGIC && se != NULL ? *cached : sift_tid_hash_read_header(rel, part, se, nrows);
	const uint64 slot_bytes = sift_tid_hash_slot_bytes(hdr.version),
				entries_at = sizeof(hdr) + ((UINT64_C(1) << hdr.log2_buckets) + 1) * sizeof(uint32);
	uint32		span[2];
	void	   *raw;
	int			n;

	if (cached != NULL)
		*cached = hdr;
	sift_part_read_section_bytes(rel, part, se, sizeof(hdr) + (uint64) sift_tid_hash_bucket(tid, hdr.log2_buckets) * sizeof(uint32), sizeof(span), span);
	if (span[0] > span[1] || span[1] > nrows || span[1] - span[0] > MaxAllocSize / Max(slot_bytes, sizeof(SiftTidHashHit)))
		SIFT_DAMAGE_DATA(rel, errmsg("sift: an address hash directory has a bucket past its entries"));
	raw = palloc(Max(span[1] - span[0], 1) * slot_bytes);
	*hits = palloc(Max(span[1] - span[0], 1) * sizeof(SiftTidHashHit));
	sift_part_read_section_bytes(rel, part, se, entries_at + (uint64) span[0] * slot_bytes, (uint64) (span[1] - span[0]) * slot_bytes, raw);
	n = hdr.version == SIFT_TID_HASH_VER_V3 ? hits_v3(raw, span[1] - span[0], sift_tid_hash_fp(tid), *hits) :
		hdr.version == SIFT_TID_HASH_VER_V2 ? hits_v2(raw, span[1] - span[0], sift_tid_hash_fp(tid), *hits) :
		hits_v1(raw, span[1] - span[0], *hits);
	pfree(raw);
	for (int i = 0; i < n; i++)
		if ((*hits)[i].granule_id >= part->hdr.ngranules || (hdr.version != SIFT_TID_HASH_VER_V1 && (*hits)[i].row_idx >= nrows))
			SIFT_DAMAGE_DATA(rel, errmsg("sift: an address hash directory names a row that its part does not have"));
#ifdef SIFT_TESTING
	lookups++;
	granules += n;
#endif
	return n;
}

void
sift_tid_hash_probe(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint64 nrows, uint64 tid,
					SiftTidHashProbe *probe, SiftTidHashMatch match, void *arg)
{
	SiftTidHashHit *hits;
	int			n = sift_tid_hash_find(rel, part, nrows, tid, &probe->hdr, &hits);

	for (int i = 0; i < n; i++)
	{
		uint32		g = hits[i].granule_id;
		uint64		row = (uint64) hits[i].row_idx - dir[g].row_base;

		if (i > 0 && hits[i].row_idx == SIFT_TID_HASH_NO_ROW && hits[i - 1].granule_id == g)
			continue;
		if (probe->tids == NULL || probe->granule != g)
		{
			if (probe->tids != NULL)
				pfree(probe->tids);
			probe->tids = sift_part_read_tids(rel, part, dir, g);
			probe->granule = g;
		}
		if (hits[i].row_idx == SIFT_TID_HASH_NO_ROW)
		{
			for (uint16 r = 0; r < dir[g].nrows; r++)
				if (probe->tids[r] == tid)
					match(arg, g, r);
		}
		else
		{
			if (hits[i].row_idx < dir[g].row_base || row >= dir[g].nrows)
				SIFT_DAMAGE_DATA(rel, errmsg("sift: an address hash entry names a row outside its granule"));
			if (probe->tids[row] == tid)
				match(arg, g, (uint16) row);
		}
	}
	pfree(hits);
}
