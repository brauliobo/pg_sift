/*
 * col/f2/tid/offsets_test.c - sift._test_f2_tid_offsets (SIFT_TESTING): SEC_TID_OFFSETS of every entity part of an index against the headers of its granules.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "col/f2/test_int.h"
#include "col/granule/granule.h"

PG_FUNCTION_INFO_V1(sift_test_f2_tid_offsets);

/* The granules of a part whose _tid chunk ends where SEC_TID_OFFSETS says, read from their headers */
static uint64
exact_granules(Relation rel, const SiftPart *part)
{
	const SiftSecDirEntry *gs = sift_part_section(part, SEC_GRANULES);
	const SiftGranuleDesc *dir = sift_part_granule_dir(rel, part);
	const uint32 *ends = sift_part_tid_ends(rel, part);
	const uint32 hdrlen = offsetof(SiftGranuleHeader, chunks) + (part->hdr.ncols + 1) * sizeof(SiftChunkRef);
	char	   *hdr = palloc(hdrlen);
	uint64		exact = 0;

	for (uint32 g = 0; g < part->hdr.ngranules; g++)
	{
		sift_part_read_bytes(rel, part, gs->off + dir[g].data_off, hdrlen, hdr);
		exact += sift_granule_tid_end(hdr) == ends[g];
	}
	pfree(hdr);
	return exact;
}

/* (index): "parts=P granules=G exact=E", E == G when every granule's offset is its header's */
Datum
sift_test_f2_tid_offsets(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
	uint64		nparts = 0,
				granules = 0,
				exact = 0;

	for (int k = 0; k < mr.n; k++)
	{
		int			np;
		SiftPartDesc *parts = sift_manifest_read_parts(rel, &mr.entries[k], &np);

		for (int j = 0; j < np; j++)
		{
			const SiftPart *part = sift_part_open_desc(rel, &parts[j], (uint32) mr.entries[k].part_id);

			nparts++;
			granules += part->hdr.ngranules;
			exact += exact_granules(rel, part);
		}
	}
	index_close(rel, NoLock);
	PG_RETURN_TEXT_P(cstring_to_text(psprintf("parts=%llu granules=%llu exact=%llu", (unsigned long long) nparts, (unsigned long long) granules, (unsigned long long) exact)));
}

#endif							/* SIFT_TESTING */
