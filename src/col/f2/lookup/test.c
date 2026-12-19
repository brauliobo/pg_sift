#include "postgres.h"

#ifdef SIFT_TESTING

#include "col/f2/lookup/build.h"
#include "col/f2/lookup/raw_cube_int.h"
#include "col/f2/preagg/v2_int.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/test_int.h"
#include "core/derived.h"

PG_FUNCTION_INFO_V1(sift_test_derived_list);
PG_FUNCTION_INFO_V1(sift_test_derived_list_cubes);
PG_FUNCTION_INFO_V1(sift_test_derived_list_payloads);
PG_FUNCTION_INFO_V1(sift_test_entity_batches);

bool		sift_test_lookup_reverse_dims = false;

/* Store the dimensions of every cube in reverse order, its cells re-sorted: a record whose plan is not the build's */
void
sift_test_lookup_reverse_cubes(SiftPreaggBuild *pa, uint32 ng)
{
	for (int c = 0; c < pa->plan.ncubes; c++)
	{
		SiftPreaggCubeDesc *cd = &pa->plan.cube[c];
		const uint32 cell = sift_pag_cell_size(cd);
		const int	n = cd->ndims;

		for (int d = 0; d < n / 2; d++)
		{
			const uint16 leaf = cd->dim_leaf[d];
			const uint8 kind = cd->dim_kind[d];

			cd->dim_leaf[d] = cd->dim_leaf[n - 1 - d];
			cd->dim_kind[d] = cd->dim_kind[n - 1 - d];
			cd->dim_leaf[n - 1 - d] = leaf;
			cd->dim_kind[n - 1 - d] = kind;
		}
		for (uint32 k = 0; k < pa->first[c][ng]; k++)
		{
			SiftPreaggGroupHdr *gh = (SiftPreaggGroupHdr *) (pa->cells[c].data + (uint64) k * cell);
			uint16		mask = 0;

			for (int d = 0; d < n / 2; d++)
			{
				const int64 key = gh->keys[d];

				gh->keys[d] = gh->keys[n - 1 - d];
				gh->keys[n - 1 - d] = key;
			}
			for (int d = 0; d < n; d++)
				mask |= ((gh->dim_null_mask >> d) & 1) << (n - 1 - d);
			gh->dim_null_mask = mask;
		}
		for (uint32 g = 0; g < ng; g++)
		{
			/* check-complexity: allow qsort-in-loop: each granule is a separate run of at most 8192 cells */
			qsort(pa->cells[c].data + (uint64) pa->first[c][g] * cell, pa->first[c][g + 1] - pa->first[c][g], cell, sift_lookup_raw_cell_cmp);
		}
	}
}

Datum
sift_test_entity_batches(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT32(sift_test_derived_entity_batches);
}

static void
report_part(Relation rel, SiftPart *part, ReturnSetInfo *rsi, bool paired)
{
	SiftDerivedListPart *dl = sift_derived_list_open(rel, part);
	SiftPreaggPart *pa;
	const SiftPartDict *dict[2];
	const int	ndims = paired ? 2 : 1;
	bool		current;

	if (!dl)
		return;
	if (ndims > dl->hdr.n_out)
	{
		sift_derived_list_close(dl);
		return;
	}
	pa = dl->preagg;
	for (int i = 0; i < ndims; i++)
		dict[i] = sift_derived_list_dict(dl, i);
	current = sift_derived_list_mvcc_ok(dl, GetActiveSnapshot());
	for (int k = 0; k < pa->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &pa->cube[k];

		if (cd->ndims != ndims || cd->dim_leaf[0] != SIFT_DERIVED_LEAF(0) ||
			(paired && cd->dim_leaf[1] != SIFT_DERIVED_LEAF(1)))
			continue;
		for (uint32 g = 0; g < pa->hdr.ngranules; g++)
		{
			SiftPreaggGran gran;

			sift_preagg_gran_read(rel, pa, k, g, &gran);
			for (uint32 i = 0; i < gran.ncells; i++)
			{
				const SiftPreaggGroupHdr *gh = (const SiftPreaggGroupHdr *) ((char *) gran.cells + (uint64) i * sift_pag_cell_size(cd));
				const SiftPreaggMeasure *m = cd->bin_meas ? sift_pag_fact_meas(cd, gh, cd->bin_meas - 1) : NULL;
				const SiftPreaggBins *bins = cd->bin_meas ? sift_pag_fact_bins(cd, gh) : NULL;
				Datum		v[7] = {0};
				bool		n[7] = {false, false, m == NULL, bins == NULL, false, false, true};

				for (int d = 0; d < ndims; d++)
				{
					int			col = d == 0 ? 0 : 6;
					uint32		code = gh->keys[d];

					n[col] = (gh->dim_null_mask & (1 << d)) != 0;
					if (!n[col])
						v[col] = PointerGetDatum(cstring_to_text_with_len(dict[d]->bytes + dict[d]->off[code],
																		dict[d]->off[code + 1] - dict[d]->off[code]));
				}
				v[1] = Int64GetDatum(*sift_pag_fact_count(cd, gh));
				if (m)
					v[2] = Float8GetDatum(m->u.f.sum_hi + m->u.f.sum_lo);
				if (bins)
				{
					Datum		values[SIFT_PAG_NBINS];

					for (int bin = 0; bin < SIFT_PAG_NBINS; bin++)
						values[bin] = Int32GetDatum(bins->n[bin]);
					v[3] = PointerGetDatum(construct_array_builtin(values, SIFT_PAG_NBINS, INT4OID));
				}
				v[4] = BoolGetDatum(current);
				v[5] = BoolGetDatum(cd->flags & SIFT_PCUBE_ELEM_ENUM);
				f2t_srf_put(rsi, v, n);
			}
			pfree(gran.cells);
		}
	}
	sift_derived_list_close(dl);
}

static void
report_cubes(Relation rel, SiftPart *part, ReturnSetInfo *rsi, bool paired)
{
	SiftDerivedListPart *dl = sift_derived_list_open(rel, part);
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_DERIVED_LIST);

	if (!dl)
		return;
	for (int k = 0; k < dl->preagg->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &dl->preagg->cube[k];
		const uint32 ng = dl->preagg->hdr.ngranules;
		const Size	bytes = ((Size) ng + 1) * sizeof(uint32);
		uint32	   *dir = palloc(bytes);
		uint32		covered = 0;
		int			derived = 0;
		bool		fk = false;
		bool		month = false;

		sift_part_read_section_bytes(rel, part, sec, (uint64) dl->hdr.preagg_off + cd->gran_dir_off, bytes, dir);
		for (uint32 g = 0; g < ng; g++)
			covered += dir[g + 1] > dir[g];
		for (int d = 0; d < cd->ndims; d++)
		{
			derived += cd->dim_leaf[d] >= SIFT_DERIVED_LEAF_BASE;
			fk |= cd->dim_leaf[d] == dl->hdr.fk_leaf;
			month |= cd->dim_kind[d] == SIFT_PDIM_MONTH;
		}
		f2t_srf_put(rsi, (Datum[]) {Int64GetDatum(part->hdr.part_gen), Int32GetDatum(ng), Int32GetDatum(covered),
						BoolGetDatum(cd->ndims == derived || (fk && month && cd->ndims == derived + 2)), Int64GetDatum(dl->hdr.preagg_len)},
					(bool[5]) {0});
		pfree(dir);
	}
	sift_derived_list_close(dl);
}

static void
report_payload(Relation rel, SiftPart *part, ReturnSetInfo *rsi, bool paired pg_attribute_unused())
{
	uint64		len;
	const char *data = sift_part_read_section(rel, part, SEC_DERIVED_LIST, &len);
	bytea	   *payload;

	if (data == NULL)
		return;
	SIFT_INVARIANT(len >= sizeof(SiftDerivedListHdr), "read the lookup payload after the snapshot header");
	len -= sizeof(SiftDerivedListHdr);
	payload = palloc(VARHDRSZ + len);
	SET_VARSIZE(payload, VARHDRSZ + len);
	memcpy(VARDATA(payload), data + sizeof(SiftDerivedListHdr), len);
	f2t_srf_put(rsi, (Datum[]) {Int64GetDatum(part->hdr.part_gen), PointerGetDatum(payload)}, (bool[]) {false, false});
	pfree(payload);
	pfree((void *) data);
}

typedef struct ListReport
{
	void (*part)(Relation rel, SiftPart *part, ReturnSetInfo *rsi, bool paired);
	ReturnSetInfo *rsi;
	bool paired;
} ListReport;

static void
report_desc(Relation rel, uint64 part_id, const SiftPartDesc *desc, void *arg)
{
	const ListReport *report = arg;

	report->part(rel, sift_part_open_desc(rel, desc, part_id), report->rsi, report->paired);
}

static Datum
report_parts(FunctionCallInfo fcinfo, void (*report)(Relation rel, SiftPart *part, ReturnSetInfo *rsi, bool paired), bool paired)
{
	Relation rel = f2t_open_index(fcinfo, AccessShareLock);
	ListReport visit = {report, f2t_srf_begin(fcinfo), paired};

	sift_test_for_each_part(rel, report_desc, &visit);
	index_close(rel, NoLock);
	return (Datum) 0;
}

Datum
sift_test_derived_list(PG_FUNCTION_ARGS)
{
	return report_parts(fcinfo, report_part, PG_NARGS() > 1 && PG_GETARG_BOOL(1));
}

Datum
sift_test_derived_list_cubes(PG_FUNCTION_ARGS)
{
	return report_parts(fcinfo, report_cubes, false);
}

Datum
sift_test_derived_list_payloads(PG_FUNCTION_ARGS)
{
	return report_parts(fcinfo, report_payload, false);
}

#endif
