/* check-memory: allow-allocs dictionary merge arrays are bounded by the aggregate byte cap */
#include "postgres.h"
#include "core/bounds.h"
#include "miscadmin.h"

#include "agg/stats.h"
#include "col/f2/compact/hybrid.h"
#include "col/f2/lookup/build.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/delta.h"
#include "col/granule/int.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/spool.h"
#include "col/f2/derived/ledger_dir.h"

typedef struct PreaggMergeInput
{
	const SiftPart *part;
	uint32    **codes;
} PreaggMergeInput;

static uint32
remap_code(const void *arg, uint16 leaf, uint32 code)
{
	const PreaggMergeInput *input = arg;

	return input->codes[leaf] != NULL ? input->codes[leaf][code] : code;
}

static bool
union_dictionary(Relation index, int leaf, PreaggMergeInput *inputs, int n, bool image, SiftDictEnc **out)
{
	const SiftPartDict **source = palloc_array(const SiftPartDict *, n);
	const SiftPartDict empty = {0};
	int         at = 0;

	for (int p = 0; p < n; p++)
	{
		source[p] = sift_part_dict_load(index, inputs[p].part, leaf, SIFT_DICT_KIND_STR);
		if (source[p] == NULL)
		{
			if (!image)
				return false;
			source[p] = &empty;
		}
	}
	if (!sift_preagg_merge_dictionary(source, n, out))
		return false;
	if (*out != NULL)
	{
		sift_stat_add(SIFT_STAT_PREAGG_DICT_MERGE_VALUES, (*out)->nrows);
		for (int p = 0; p < n; p++)
		{
			inputs[p].codes[leaf] = (*out)->row_codes + at;
			at += source[p]->n;
		}
	}
	return true;
}

static bool
merge_opened_parts(Relation index, const SiftPreaggIndexSpec *spec, const SiftPart **src_parts, const uint64 *src_nrows,
				   int n, SiftDerivedRecord *out, SiftDerivedBuild *build, SiftSpool *runs)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, merge_opened_parts_visits, count));
	int         ncols = spec->plan.ncols;
	PreaggMergeInput *inputs = palloc_array(PreaggMergeInput, n);
	SiftPreaggMergePart *parts = palloc_array(SiftPreaggMergePart, n);
	SiftDictEnc **dicts = palloc0_array(SiftDictEnc *, ncols);
	const SiftPreaggMergeDicts dictionaries = {.base = (const SiftDictEnc *const *) dicts,.ncols = ncols};
	SiftSecInput sec[2] = {{.tag = SEC_PREAGG}};
	SiftPreaggGranularity mode = spec->granularity == SIFT_PREAGG_GRANULE ? SIFT_PREAGG_GRANULE : SIFT_PREAGG_PART;
	SiftPartIn  in = {.part_id = SIFT_DERIVED_PART_ID,.level = Max(out->part.level, 1),
		.ncols = ncols,.sections = sec,.nsections = 1,.inline_extent_cap = -1};
	SiftPartBuf dictsec;

#ifdef SIFT_TESTING
	sift_merge_width = Max(sift_merge_width, (uint64) n);
#endif

	for (int i = 0; i < n; i++)
	{
		inputs[i] = (PreaggMergeInput) {.part = src_parts[i], .codes = palloc0_array(uint32 *, ncols)};
		parts[i] = (SiftPreaggMergePart) {.rel = index,.part = sift_preagg_part_open(index, inputs[i].part),
			.remap = remap_code,.remap_arg = &inputs[i]};
		in.nrows += src_nrows[i];
	}
	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
		if (!union_dictionary(index, leaf, inputs, n, bms_is_member(leaf, spec->image_leaves), &dicts[leaf]))
			return false;
	sec[0].data = sift_preagg_merge_parts(parts, n, mode, &dictionaries, &sec[0].len);
	if (sec[0].data == NULL)
		return false;
	in.ngranules = ((const SiftPreaggSecHdr *) sec[0].data)->ngranules;
	dictsec = sift_dicts_section(dictionaries.base, ncols, 0, NULL);
	if (dictsec.len > 0)
	{
		sec[1] = (SiftSecInput) {.tag = SEC_DICTS,.data = dictsec.data,.len = dictsec.len};
		in.nsections = lengthof(sec);
	}
	if (runs != NULL)
	{
		const uint64 header[] = {in.nrows, sec[0].len, sec[1].len};

		sift_spool_write(runs, header, sizeof(header));
		for (int i = 0; i < in.nsections; i++)
			sift_spool_write(runs, sec[i].data, sec[i].len);
		return true;
	}
	in.part_gen = out->link.derived_gen = sift_manifest_new_gen(index, 1);
	in.compress_sections = true;
	out->part = sift_part_write(index, &in);
	sift_uncommitted_guard_track_part(&build->guard, &out->part, SIFT_DERIVED_PART_ID);
	return true;
}

static bool
merge_records(Relation index, const SiftPreaggIndexSpec *spec, const SiftDerivedRecord **records, int n,
			  SiftDerivedRecord *out, SiftDerivedBuild *build)
{
	const SiftPart **src_parts = palloc_array(const SiftPart *, n);
	uint64	   *src_nrows = palloc_array(uint64, n);

	for (int i = 0; i < n; i++)
	{
		src_parts[i] = sift_part_open_desc(index, &records[i]->part, SIFT_DERIVED_PART_ID);
		src_nrows[i] = records[i]->part.nrows;
	}
	return merge_opened_parts(index, spec, src_parts, src_nrows, n, out, build, NULL);
}

bool
sift_preagg_dv_subtract_section(Relation index, Relation base_rel, const SiftPreaggIndexSpec *spec,
								const SiftDerivedRecord *target, const SiftPreaggDvPart *deltas, int ndeltas,
								SiftSecInput sec[2], int *nsections)
{
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext work_cx = sift_mem_allocset_create(outer, "sift preagg dv subtract");
	MemoryContext gran_cx = sift_mem_allocset_create(work_cx, "sift preagg dv granule");
	SiftPart   *target_part;
	SiftPreaggPart *pp;
	SiftPreaggCubeDesc cd;
	const SiftPartDict *cell_dicts[SIFT_PREAGG_MAX_DIMS] = {0};
	SiftPreaggGran gran;
	SiftPreaggReads reads;
	SiftPartBuf cells_buf = {0};
	SiftPartBuf dist_buf = {0};
	uint32		csize, nd, nlive = 0;
	uint32		first[2] = {0, 0};
	uint32	   *first_ptr = first;
	bool		result = false;

	MemoryContextSwitchTo(work_cx);
	target_part = sift_part_open_desc(index, &target->part, SIFT_DERIVED_PART_ID);
	pp = sift_preagg_part_open(index, target_part);
	if (pp == NULL || pp->hdr.ncubes != 1 || pp->hdr.ngranules != 1)
		goto cleanup;
	cd = pp->cube[0];
	if (cd.nsketches != 0 || (cd.flags & (SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM | SIFT_PCUBE_ELEM_ENUM_NN)))
		goto cleanup;
	for (int d = 0; d < cd.ndims; d++)
	{
		if (cd.dim_kind[d] == SIFT_PDIM_IMAGE32)
			goto cleanup;
		if (cd.dim_kind[d] == SIFT_PDIM_DICT32)
		{
			cell_dicts[d] = sift_part_dict_load(index, target_part, cd.dim_leaf[d], SIFT_DICT_KIND_STR);
			if (cell_dicts[d] == NULL)
				goto cleanup;
		}
	}
	sift_preagg_gran_read(index, pp, 0, 0, &gran);
	if (gran.ncells == 0)
		goto cleanup;
	reads = (SiftPreaggReads) {
		.meas = cd.nmeasures >= 32 ? ~UINT32_C(0) : (UINT32_C(1) << cd.nmeasures) - 1,
		.minmax = cd.nmeasures >= 32 ? ~UINT32_C(0) : (UINT32_C(1) << cd.nmeasures) - 1,
		.dist = cd.ndistinct >= 32 ? ~UINT32_C(0) : (UINT32_C(1) << cd.ndistinct) - 1,
		.cell_dict = cell_dicts
	};
	for (int m = 0; m < cd.nmeasures; m++)
		if (cd.meas_kind[m] >= SIFT_PMEAS_F4)
			reads.float_sum |= UINT32_C(1) << m;
	for (int i = 0; i < ndeltas; i++)
	{
		SiftPart   *bpart = sift_part_open_desc(base_rel, &deltas[i].desc, deltas[i].part_id);
		const SiftGranuleDesc *bdir = sift_part_granule_dir(base_rel, bpart);
		bool	   *want = palloc0_array(bool, bpart->hdr.ncols);

		sift_preagg_v2_subtract_cols(&cd, &reads, want);
		if ((cd.flags & SIFT_PCUBE_ELEMENTS) && spec->group_leaf >= 0 && spec->group_leaf < bpart->hdr.ncols)
			want[spec->group_leaf] = true;
		for (int k = 0; k < deltas[i].ngrans; k++)
		{
			const uint32 g = deltas[i].grans[k].granule;
			const uint16 nrows = deltas[i].grans[k].nrows;
			char	   *bytes;
			SiftGranuleView v;
			bool		ok;

			if (nrows == 0)
				continue;
			MemoryContextSwitchTo(gran_cx);
			/* check-memory: allow bounded to one base granule */
			bytes = MemoryContextAllocHuge(CurrentMemoryContext, bdir[g].data_len);
			sift_part_read_granule_into(base_rel, bpart, g, want, &bdir[g], bytes);
			v = sift_granule_open_part(base_rel, bpart, bytes, bdir[g].data_len, &bdir[g]);
			ok = sift_preagg_v2_subtract(&cd, &gran, &v, deltas[i].grans[k].rows, nrows, &reads);
			MemoryContextSwitchTo(work_cx);
			MemoryContextReset(gran_cx);
			if (!ok)
				goto cleanup;
		}
	}
	csize = sift_pag_cell_size(&cd);
	nd = sift_pag_cell_ndist(&cd);
	cd.flags &= ~SIFT_PCUBE_NULL_GROUPS;
	for (uint32 c = 0; c < gran.ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(&cd, gran.cells, c);
		SiftPreaggGroupHdr *dst_grp;

		if (grp->row_count == 0)
			continue;
		if (grp->dim_null_mask != 0)
			cd.flags |= SIFT_PCUBE_NULL_GROUPS;
		sift_part_buf_append(&cells_buf, grp, csize);
		dst_grp = (SiftPreaggGroupHdr *) (cells_buf.data + cells_buf.len - csize);
		dst_grp->flags &= ~SIFT_PGRP_DIST_OVERFLOW;
		for (uint32 d = 0; d < nd; d++)
		{
			SiftPreaggDistRef *ref = (SiftPreaggDistRef *) sift_pag_dist(&cd, dst_grp, (int) d);
			const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;

			if ((ref->mode & SIFT_PDIST_SAT_TOUCHED) != 0)
				goto cleanup;
			if (mode == SIFT_PDIST_EMPTY || mode == SIFT_PDIST_OVERFLOW || ref->len == 0)
			{
				ref->off = (uint32) dist_buf.len;
				ref->len = 0;
				ref->mode = mode;
				if (mode == SIFT_PDIST_OVERFLOW)
					dst_grp->flags |= SIFT_PGRP_DIST_OVERFLOW;
			}
			else
			{
				uint8	   *dbytes = sift_preagg_gran_dist_read(index, &gran, ref);
				const uint32 off = (uint32) dist_buf.len;

				sift_part_buf_append(&dist_buf, dbytes, ref->len);
				if ((ref->mode & SIFT_PDIST_PATCHED) == 0)
					pfree(dbytes);
				ref->off = off;
				ref->mode = mode;
			}
		}
		nlive++;
	}
	if (!sift_preagg_v2_cells_fit(1, &cd, 1, &cells_buf, &dist_buf, nlive))
		goto cleanup;
	first[1] = nlive;
	cd.max_groups_per_gran = nlive;
	MemoryContextSwitchTo(outer);
	sec[0] = (SiftSecInput) {.tag = SEC_PREAGG};
	sec[0].data = sift_preagg_v2_assemble(1, &cd, NULL, 1, pp->hdr.flags, &first_ptr, &cells_buf, &dist_buf, &sec[0].len);
	*nsections = 1;
	if (sift_part_section(target_part, SEC_DICTS) != NULL)
	{
		uint64		dlen = 0;
		void	   *ddata = sift_part_read_section(index, target_part, SEC_DICTS, &dlen);

		if (ddata != NULL && dlen > 0)
		{
			sec[1] = (SiftSecInput) {.tag = SEC_DICTS, .data = ddata, .len = dlen};
			*nsections = 2;
		}
	}
	result = true;
cleanup:
	MemoryContextSwitchTo(outer);
	MemoryContextDelete(work_cx);
	return result;
}

static bool
mergeable(const SiftDerivedRecord *r)
{
	return r != NULL && r->link.derived_gen != 0 &&
		!(r->link.flags & (SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BASE_DICT_REF |
						   SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV));
}

static bool
relink_granules(Relation index, const SiftPartDesc *desc, const uint64 *gens, int n,
                 const SiftDerivedLedger *previous, SiftDerivedBuild *build, bool joined)
{
	sift_phase_visit(sift_resource_id(col_derived_lineage, relink_granules_visits, count));
	uint64 rows = 0, granules = 0;
	SiftDerivedRecord r;

	/* Validate the entire join before appending to the forward-only ledger. */
	for (int i = 0; i < n; i++)
	{
		int pos = sift_derived_lower(previous, gens[i]);
		uint64 covered = 0;

		while (sift_derived_next_record(previous, gens[i], &pos, &r))
		{
			if (r.granule != covered || !r.link.derived_gen || r.link.src_dv_gen || r.link.src_ndead ||
				(r.link.flags & (SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV)) ||
				(!joined && (r.link.flags & SIFT_DERIVED_BASE_DICT_REF)) || !sift_preagg_index_source_current(index, NULL, &r, previous->verdict))
				return false;
			covered += sift_derived_granule_span(&r);
			rows += r.part.nrows;
		}
		if (!covered)
			return false;
		granules += covered;
	}
	if (rows != desc->nrows || granules != desc->ngranules)
		return false;
	granules = 0;
	for (int i = 0; i < n; i++)
	{
		int pos = sift_derived_lower(previous, gens[i]);

		while (sift_derived_next_record(previous, gens[i], &pos, &r))
		{
			r.link.src_gen = desc->part_gen;
			r.granule = granules;
			granules += sift_derived_granule_span(&r);
			sift_derived_append(build, &r);
		}
	}
	return true;
}

bool
sift_preagg_index_merge(Relation index, const SiftDerivedBase *base, const void *opaque,
						const SiftDerivedSourcePart *src, const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	const SiftPreaggIndexSpec *spec = opaque;
	const SiftPartDesc *desc = &src->part;
	const SiftDerivedRecord **members;
	uint64      len;
	uint64      rows = 0;
	const bool  by_granule = spec->granularity == SIFT_PREAGG_GRANULE;
	int         n;
	SiftPart   *part;
	const uint64 *gens;
	SiftDerivedRecord record = {.link = {.src_gen = desc->part_gen},.part = {.level = desc->level}};

	if (src->patched || desc->dv_blk != InvalidBlockNumber || desc->ndead != 0 || desc->col_delta_nblocks != 0)
		return false;
	part = sift_part_open_desc(base->rel, desc, src->part_id);
	gens = sift_part_read_section(base->rel, part, SEC_JOIN_SOURCE_GENS, &len);
	const bool joined = gens != NULL;
	if (!joined)
		gens = sift_part_read_section(base->rel, part, SEC_GRANULE_SOURCE_GENS, &len);
	if (gens == NULL && !by_granule)
		gens = sift_part_read_section(base->rel, part, SEC_COMPACT_SOURCE_GENS, &len);
	if (gens == NULL || len == 0)
		return false;
	if (len % sizeof(*gens) != 0 || len / sizeof(*gens) > INT_MAX)
		SIFT_SEG_CORRUPT(base->rel, desc->part_gen, "The joined part has an invalid source generation section.");
	n = (int) (len / sizeof(*gens));
	if (by_granule)
		return relink_granules(index, desc, gens, n, previous, build, joined);
	if (spec->lookup.decl != NULL)
		return false;
	members = palloc_array(const SiftDerivedRecord *, n);
	for (int i = 0; i < n; i++)
	{
		members[i] = sift_derived_record(previous, gens[i]);
		if (!mergeable(members[i]) || members[i]->link.src_dv_gen != 0 || members[i]->link.src_ndead != 0)
			return false;
		rows += members[i]->part.nrows;
	}
	if (rows != desc->nrows || !merge_records(index, opaque, members, n, &record, build))
		return false;
	sift_derived_append(build, &record);
	return true;
}

static const SiftPart *
read_run(Relation index, SiftSpool *runs, int ncols, uint64 *rows)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, read_run_visits, count));
	uint64 header[3];
	SiftSecInput sec[2] = {{.tag = SEC_PREAGG}, {.tag = SEC_DICTS}};
	SiftPartDesc desc;
	SiftPartIn in = {.part_id = SIFT_DERIVED_PART_ID,.level = 1,.ncols = ncols,
		.ngranules = 1,.sections = sec,.inline_extent_cap = -1};

	sift_spool_read(runs, header, sizeof(header));
	*rows = in.nrows = header[0];
	in.nsections = header[2] ? 2 : 1;
	for (int i = 0; i < in.nsections; i++)
	{
		void *data = palloc(header[i + 1]);

		sec[i].len = header[i + 1];
		sift_spool_read(runs, data, sec[i].len);
		sec[i].data = data;
	}
	return sift_part_in_memory(index, &in, &desc);
}

static bool
global_merge(Relation index, const SiftPreaggIndexSpec *spec, SiftDerivedBuild *build,
			 const SiftDerivedRecord *prior, const SiftPart *adjusted, int count, uint64 largest, SiftDerivedRecord *record)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, global_merge_visits, count));
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext batch = sift_mem_allocset_create(outer, "sift global merge inputs");
	enum { RunCapacity = 16 };

	SiftSpool *runs = NULL;
	int cursor = 0;
	bool ok = true;

	for (;;)
	{
		const uint64 limit = build->budget / 8;
		const uint64 fixed = sizeof(PreaggMergeInput) + sizeof(SiftPreaggMergePart) + sizeof(SiftPreaggPart) +
			sizeof(SiftPart) + spec->plan.ncols * sizeof(uint32 *);
		const uint64 input = fixed + Max(largest, 2 * BLCKSZ) + (runs ? largest : 0);
		const int fan = Min(RunCapacity, limit / input);

		if (fan < Min(count, 2))
		{
			if (runs)
				sift_spool_close(runs);
			ok = false;
			break;
		}
		SiftSpool *next = count > fan ? sift_spool_budget(build->budget / 16) : NULL;

		largest = 0;
		for (int start = 0; start < count; start += fan)
		{
			const int n = Min(fan, count - start);
			const SiftPart *parts[RunCapacity];
			uint64 rows[RunCapacity];
			uint64 charge = n * input;

			CHECK_FOR_INTERRUPTS();
			MemoryContextSwitchTo(batch);
			SiftMemGrant *grant = palloc0(sizeof(*grant));

			sift_mem_commit(grant, batch, charge);
			for (int i = 0; i < n; i++)
			{
				SiftDerivedRecord item;

				if (runs != NULL)
					parts[i] = read_run(index, runs, spec->plan.ncols, &rows[i]);
				else if (prior != NULL && start + i == 0)
				{
					parts[i] = adjusted != NULL ? adjusted :
						sift_part_open_desc(index, &prior->part, SIFT_DERIVED_PART_ID);
					rows[i] = prior->part.nrows;
				}
				else
				{
					do
					{
						Assert(cursor < build->ledger.n);
						sift_derived_get(&build->ledger, cursor++, &item);
					} while (!mergeable(&item) || (prior != NULL && (item.link.flags & SIFT_DERIVED_GLOBAL_MEMBER)));
					parts[i] = sift_part_open_desc(index, &item.part, SIFT_DERIVED_PART_ID);
					rows[i] = item.part.nrows;
				}
				const SiftSecDirEntry *sec = sift_part_section(parts[i], SEC_PREAGG);

				if (sec && (sec->flags & SIFT_SEC_FLAG_COMPRESSED))
				{
					charge += sift_part_decoded_size(index, parts[i], sec);
					if (charge > limit)
					{
						ok = false;
						break;
					}
				}
			}
			const uint64 before = next != NULL ? sift_spool_len(next) : 0;

			if (ok)
			{
				sift_mem_commit(grant, batch, charge);
				ok = merge_opened_parts(index, spec, parts, rows, n, record, build, next);
			}
			if (next != NULL)
				largest = Max(largest, sift_spool_len(next) - before);
			MemoryContextSwitchTo(outer);
			MemoryContextReset(batch);
			if (!ok)
				break;
		}
		if (runs != NULL)
			sift_spool_close(runs);
		if (next == NULL)
			break;
		if (!ok)
		{
			sift_spool_close(next);
			break;
		}
		runs = next;
		sift_spool_rewind(runs);
		count = 1 + (count - 1) / fan;
	}
	MemoryContextDelete(batch);
	return ok;
}

void
sift_preagg_index_finish(Relation index, const void *opaque, const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, preagg_index_finish_visits, count));
	const SiftPreaggIndexSpec *spec = opaque;
	SiftDerivedLedger *current = &build->ledger;
	SiftDerivedRecord record = {.link = {.src_gen = SIFT_DERIVED_GLOBAL_GEN}};
	const SiftDerivedRecord *prior;
	SiftDerivedRecord item;
	SiftPreaggDvState *st = build->am_state;
	int         n = 0;
	int         old_members = 0;
	int         retained = 0;
	int         added = 0;
	uint64		total_nrows = 0;
	uint64		largest = 0;
	bool        incremental;

	if (spec->lookup.decl != NULL || spec->granularity != SIFT_PREAGG_GLOBAL || current->n == 0)
		return;
	prior = previous != NULL ? sift_derived_record(previous, SIFT_DERIVED_GLOBAL_GEN) : NULL;
	for (int i = 0; previous != NULL && i < previous->n; i++)
	{
		sift_derived_get(previous, i, &item);
		old_members += (item.link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0;
	}
	for (int i = 0; i < current->n; i++)
	{
		const SiftDerivedRecord *r = sift_derived_get(current, i, &item);

		if (mergeable(r))
		{
			total_nrows += r->part.nrows;
			largest = Max(largest, r->part.nbytes);
			if (r->link.flags & SIFT_DERIVED_GLOBAL_MEMBER)
				retained++;
			else
				added++;
		}
	}
	incremental = prior != NULL && retained == old_members;
	if (incremental && added == 0 && (st == NULL || st->ndeltas == 0))
		record = *prior;
	else if (retained + added > 0)
	{
		const SiftPart *adjusted = NULL;
		SiftPartDesc desc;

		if (incremental && st != NULL && st->ndeltas > 0)
		{
			SiftSecInput sec[2];
			int nsections = 0;

			incremental = sift_preagg_dv_subtract_section(index, st->base_rel, spec, prior,
														 st->deltas, st->ndeltas, sec, &nsections);
			if (incremental)
			{
				SiftPartIn in = {.part_id = SIFT_DERIVED_PART_ID,.level = 1,.ncols = spec->plan.ncols,
					.nrows = total_nrows,.ngranules = 1,.sections = sec,.nsections = nsections,.inline_extent_cap = -1};

				if (added == 0)
				{
					in.part_gen = record.link.derived_gen = sift_manifest_new_gen(index, 1);
					in.compress_sections = true;
					record.part = sift_part_write(index, &in);
					sift_uncommitted_guard_track_part(&build->guard, &record.part, SIFT_DERIVED_PART_ID);
				}
				else
				{
					in.nrows = prior->part.nrows;
					adjusted = sift_part_in_memory(index, &in, &desc);
					largest = Max(largest, desc.nbytes);
				}
			}
		}
		n = added + (incremental ? 1 : retained);
		if (incremental)
			largest = Max(largest, prior->part.nbytes);
		if (!record.link.derived_gen &&
			global_merge(index, spec, build, incremental ? prior : NULL, adjusted, n, largest, &record))
			sift_stat_add(SIFT_STAT_GLOBAL_ROLLUP_INPUTS, n);
	}
	SiftSpool *updated = current->output != NULL ? sift_spool_budget(build->budget / 16) : NULL;

	for (int i = 0; i < current->n; i++)
	{
		SiftDerivedRecord *r = sift_derived_get(current, i, &item);

		r->link.flags &= ~SIFT_DERIVED_GLOBAL_MEMBER;
		if (record.link.derived_gen != 0 && mergeable(r))
			r->link.flags |= SIFT_DERIVED_GLOBAL_MEMBER;
		if (updated != NULL)
			sift_spool_write(updated, r, sizeof(*r));
		else
			current->records[i] = *r;
	}
	if (updated != NULL)
	{
		sift_spool_close(current->output->records);
		current->output->records = updated;
	}
	if (record.link.derived_gen != 0)
		sift_derived_append(build, &record);
	if (updated != NULL)
		sift_spool_rewind(updated);
}
