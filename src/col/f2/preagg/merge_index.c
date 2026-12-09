/* check-memory: allow-allocs dictionary merge arrays are bounded by the aggregate byte cap */
#include "postgres.h"

#include "col/f2/compact/hybrid.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/granule/int.h"
#include "core/f2/proj.h"
#include "core/memtrack.h"
#include "core/page_io.h"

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
union_dictionary(Relation index, int leaf, PreaggMergeInput *inputs, int n, SiftDictEnc **out)
{
	const SiftPartDict **source = palloc_array(const SiftPartDict *, n);
	uint64      total = 0;
	const char **strings;
	uint32     *lengths;
	int         at = 0;

	for (int p = 0; p < n; p++)
	{
		source[p] = sift_part_dict_load(index, inputs[p].part, leaf, SIFT_DICT_KIND_STR);
		if (source[p] == NULL)
			return false;
		total += source[p]->n;
	}
	if (total > SIFT_PAG_AGG_CAP / (sizeof(*strings) + sizeof(*lengths)))
		return false;
	strings = palloc_array(const char *, total);
	lengths = palloc_array(uint32, total);
	for (int p = 0; p < n; p++)
		for (uint32 c = 0; c < source[p]->n; c++, at++)
		{
			strings[at] = source[p]->bytes + source[p]->off[c];
			lengths[at] = source[p]->off[c + 1] - source[p]->off[c];
		}
	*out = sift_dict_enc_build(&(SiftColIn) {.kind = SIFT_CELL_STR,.s = strings,.slen = lengths}, at);
	if (*out == NULL)
		return false;
	at = 0;
	for (int p = 0; p < n; p++)
	{
		inputs[p].codes[leaf] = (*out)->row_codes + at;
		at += source[p]->n;
	}
	return true;
}

static bool
merge_records(Relation index, const SiftPreaggIndexSpec *spec, const SiftDerivedRecord **records, int n,
			  SiftDerivedRecord *out, SiftDerivedBuild *build)
{
	int         ncols = spec->plan.ncols;
	PreaggMergeInput *inputs = palloc_array(PreaggMergeInput, n);
	SiftPreaggMergePart *parts = palloc_array(SiftPreaggMergePart, n);
	SiftDictEnc **dicts = palloc0_array(SiftDictEnc *, ncols);
	const SiftPreaggMergeDicts dictionaries = {.base = (const SiftDictEnc *const *) dicts,.ncols = ncols};
	SiftSecInput sec[2] = {{.tag = SEC_PREAGG}};
	SiftPreaggGranularity mode = spec->granularity == SIFT_PREAGG_GRANULE ? SIFT_PREAGG_GRANULE : SIFT_PREAGG_PART;
	SiftPartIn  in = {.part_id = SIFT_PROJ_PART_ID,.level = Max(out->part.level, 1),
		.ncols = ncols,.sections = sec,.nsections = 1,.inline_extent_cap = -1};
	SiftPartBuf dictsec;

	for (int i = 0; i < n; i++)
	{
		inputs[i] = (PreaggMergeInput) {.part = sift_part_open_desc(index, &records[i]->part, SIFT_PROJ_PART_ID),
			.codes = palloc0_array(uint32 *, ncols)};
		parts[i] = (SiftPreaggMergePart) {.rel = index,.part = sift_preagg_part_open(index, inputs[i].part),
			.remap = remap_code,.remap_arg = &inputs[i]};
		in.nrows += records[i]->part.nrows;
	}
	for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
		if (!union_dictionary(index, leaf, inputs, n, &dicts[leaf]))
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
	in.part_gen = out->link.derived_gen = sift_manifest_new_gen(index, 1);
	out->part = sift_part_write(index, &in);
	sift_uncommitted_guard_track_part(&build->guard, &out->part, SIFT_PROJ_PART_ID);
	return true;
}

static bool
mergeable(const SiftDerivedRecord *r)
{
	return r != NULL && r->link.derived_gen != 0 && r->link.src_dv_gen == 0 && r->link.src_ndead == 0 &&
		!(r->link.flags & (SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BASE_DICT_REF));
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
	int         n;
	SiftPart   *part;
	const uint64 *gens;
	SiftDerivedRecord record = {.link = {.src_gen = desc->part_gen},.part = {.level = desc->level}};

	if (spec->lookup.decl != NULL || desc->dv_blk != InvalidBlockNumber || desc->ndead != 0 || desc->col_delta_nblocks != 0)
		return false;
	part = sift_part_open_desc(base->rel, desc, src->part_id);
	gens = sift_part_read_section(base->rel, part, SEC_JOIN_SOURCE_GENS, &len);
	if (gens == NULL && spec->granularity != SIFT_PREAGG_GRANULE)
		gens = sift_part_read_section(base->rel, part, SEC_COMPACT_SOURCE_GENS, &len);
	if (gens == NULL || len == 0)
		return false;
	if (len % sizeof(*gens) != 0 || len / sizeof(*gens) > INT_MAX)
		SIFT_SEG_CORRUPT(base->rel, desc->part_gen, "The joined part has an invalid source generation section.");
	n = (int) (len / sizeof(*gens));
	members = palloc_array(const SiftDerivedRecord *, n);
	for (int i = 0; i < n; i++)
	{
		members[i] = sift_derived_record(previous, gens[i]);
		if (!mergeable(members[i]))
			return false;
		rows += members[i]->part.nrows;
	}
	if (rows != desc->nrows || !merge_records(index, opaque, members, n, &record, build))
		return false;
	sift_derived_append(build, &record);
	return true;
}

void
sift_preagg_index_finish(Relation index, const void *opaque, const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	const SiftPreaggIndexSpec *spec = opaque;
	SiftDerivedLedger *current = &build->ledger;
	SiftDerivedRecord record = {.link = {.src_gen = SIFT_DERIVED_GLOBAL_GEN}};
	const SiftDerivedRecord *prior;
	const SiftDerivedRecord **members;
	bool        changed;
	int         n = 0;
	int         old_members = 0;

	if (spec->lookup.decl != NULL || spec->granularity != SIFT_PREAGG_GLOBAL || current->n == 0)
		return;
	prior = previous != NULL ? sift_derived_record(previous, SIFT_DERIVED_GLOBAL_GEN) : NULL;
	changed = prior == NULL;
	members = palloc_array(const SiftDerivedRecord *, current->n);
	for (int i = 0; previous != NULL && i < previous->n; i++)
		old_members += (previous->records[i].link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0;
	for (int i = 0; i < current->n; i++)
	{
		SiftDerivedRecord *r = &current->records[i];

		if (mergeable(r))
		{
			changed |= !(r->link.flags & SIFT_DERIVED_GLOBAL_MEMBER);
			members[n++] = r;
		}
		r->link.flags &= ~SIFT_DERIVED_GLOBAL_MEMBER;
	}
	if (n == 0)
		return;
	if (!changed && n == old_members)
		record = *prior;
	else if (!merge_records(index, spec, members, n, &record, build))
		return;
	for (int i = 0; i < current->n; i++)
		if (mergeable(&current->records[i]))
			current->records[i].link.flags |= SIFT_DERIVED_GLOBAL_MEMBER;
	sift_derived_append(build, &record);
}
