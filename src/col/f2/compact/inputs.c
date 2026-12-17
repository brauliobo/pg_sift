/*
 * col/f2/compact/inputs.c - the inputs of a compaction: their parts opened with the rows of each granule and their dead rows, and whether one shares a packed page.
 */
#include "postgres.h"

#include "col/f2/compact/compact.h"
#include "col/f2/compact/dead.h"
#include "col/f2/part/idx.h"
#include "col/f2/store/store.h"
#include "core/spool.h"

SiftCompactIn *
sift_compact_read_inputs(Relation rel, uint64 part_id, const SiftPartDesc *parts, int nparts, const uint64 *gens, int ngens, SiftXidHorizonCache *hc, SiftSpool *source)
{
	SiftCompactIn  *in;
	const SiftF2Store *store = sift_f2_store_open(rel);
	SiftPartGenIndex by_gen = {0};

	if (ngens < 1)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift: a compaction of partition %llu needs at least one part generation", (unsigned long long) part_id)));
	in = palloc0(ngens * sizeof(SiftCompactIn));
	if (gens != NULL)
		sift_part_gen_idx_init(&by_gen, parts, nparts);
	for (int i = 0; i < ngens; i++)
	{
		const SiftPartDesc *found = &in[i].d;
		MemoryContext icx;
		SiftPart   *part;
		SiftGranuleDesc *dir;

		if (source)
			sift_spool_read(source, &in[i].d, sizeof(in[i].d));
		else
			found = sift_part_gen_idx_find(&by_gen, gens[i]);
		if (found == NULL)
			ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("sift: partition %llu has no part of generation %llu", (unsigned long long) part_id, (unsigned long long) gens[i])));
		part = sift_compact_open_input(rel, found, (uint32) part_id, &icx);
		dir = sift_part_granule_dir(rel, part);
		in[i].d = *found;
		in[i].ngranules = in[i].g_hi = part->hdr.ngranules;
		in[i].grows = palloc(Max(in[i].ngranules, 1) * sizeof(uint16));
		for (uint32 g = 0; g < in[i].ngranules; g++)
			in[i].grows[g] = dir[g].nrows;
		pfree(dir);
		if (store->host->build_col_remap != NULL)
			in[i].remap = store->host->build_col_remap(store, rel, part, CurrentMemoryContext);
		MemoryContextDelete(icx);
		in[i].dead = sift_compact_bits_of(rel, found, in[i].ngranules, in[i].grows, hc);
	}
	if (gens != NULL)
		sift_part_gen_idx_free(&by_gen);
	return in;
}

/* A packed page is shared by the slots of parts of other partitions: whether a page is still referenced is decided, and its release committed, under the relation-wide lock of the splits */
bool
sift_compact_any_packed_slot(const SiftCompactIn *in, int ngens)
{
	for (int i = 0; i < ngens; i++)
		if (in[i].d.flags & SIFT_PART_FLAG_PACKED_SLOT)
			return true;
	return false;
}
