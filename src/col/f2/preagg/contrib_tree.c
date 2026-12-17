/*
 * col/f2/preagg/contrib_tree.c - Persistent CoW Contribution Tree and
 * per-state-stream retractable rollups for Format 2.4 global pre-aggregates.
 */
#include "postgres.h"
#include "core/bounds.h"
#include "miscadmin.h"

#include "col/f2/compact/hybrid.h"
#include "col/f2/derived/ledger_dir.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/contrib_tree.h"
#include "col/f2/preagg/engine.h"
#include "col/f2/preagg/merge.h"
#include "col/f2/preagg/stats_test.h"
#include "agg/stats.h"
#include "col/granule/int.h"
#include "core/memtrack.h"
#include "core/spool.h"

#ifdef SIFT_TESTING
int			sift_test_fail_contrib_level = 0;
#endif

typedef struct ContribNodeRef
{
	SiftDerivedRecord rec;
	uint64		src_gen_lo;
	uint64		src_gen_hi;
	uint32		stream_caps;
	SiftPreaggKeyBound key_lo;
	SiftPreaggKeyBound key_hi;
	bool		has_keys;
} ContribNodeRef;

typedef struct ContribDictInput
{
	const SiftPart *part;
	const uint32 **codes;
} ContribDictInput;

static uint64
mix_u64(uint64 x)
{
	x ^= x >> 30;
	x *= UINT64_C(0xbf58476d1ce4e5b9);
	x ^= x >> 27;
	x *= UINT64_C(0x94d049bb133111eb);
	x ^= x >> 31;
	return x;
}

static uint64
contrib_children_hash(const ContribNodeRef *children, int n)
{
	uint64		h = UINT64_C(0x9e3779b97f4a7c15) ^ (uint64) n;

	for (int i = 0; i < n; i++)
	{
		h = mix_u64(h ^ mix_u64(children[i].rec.link.src_gen));
		h = mix_u64(h ^ mix_u64(children[i].rec.link.derived_gen));
	}
	return h;
}

static uint32
contrib_remap_code(const void *arg, uint16 leaf, uint32 code)
{
	const ContribDictInput *in = arg;

	return in->codes[leaf] != NULL ? in->codes[leaf][code] : code;
}

static bool
extract_part_key_bounds(Relation index, const SiftPreaggPart *pa, SiftPreaggKeyBound *lo, SiftPreaggKeyBound *hi)
{
	SiftPreaggGran gran = {0};

	memset(lo, 0, sizeof(*lo));
	memset(hi, 0, sizeof(*hi));
	if (pa == NULL || pa->hdr.ncubes < 1 || pa->hdr.ngranules < 1)
		return false;
	sift_preagg_gran_read(index, pa, 0, 0, &gran);
	if (gran.ncells == 0)
	{
		if (gran.cells != NULL)
			pfree(gran.cells);
		return false;
	}
	{
		const SiftPreaggCubeDesc *cd = &pa->cube[0];
		const SiftPreaggGroupHdr *first = sift_pag_group(cd, gran.cells, 0);
		const SiftPreaggGroupHdr *last = sift_pag_group(cd, gran.cells, gran.ncells - 1);

		lo->dim_null_mask = first->dim_null_mask;
		lo->ndims = cd->ndims;
		memcpy(lo->keys, first->keys, sizeof(lo->keys));
		hi->dim_null_mask = last->dim_null_mask;
		hi->ndims = cd->ndims;
		memcpy(hi->keys, last->keys, sizeof(hi->keys));
	}
	pfree(gran.cells);
	return true;
}

static void *
serialize_contrib_sec(const SiftPreaggIndexSpec *spec, uint32 level, uint64 logical_id,
					  uint64 derived_gen, BlockNumber block_ref, uint32 nbytes,
					  const ContribNodeRef *children, int nchildren,
					  const SiftPreaggKeyBound *key_lo, const SiftPreaggKeyBound *key_hi,
					  uint32 cube_mask, uint32 stream_caps, uint64 *out_len)
{
	const Size	hdr_sz = sizeof(SiftPreaggContribSecHdr);
	const Size	total = hdr_sz + (Size) nchildren * sizeof(SiftPreaggContribChild);
	char	   *buf = palloc0(total);
	SiftPreaggContribSecHdr *hdr = (SiftPreaggContribSecHdr *) buf;
	SiftPreaggContribChild *out = (SiftPreaggContribChild *) (buf + hdr_sz);

	hdr->magic = SIFT_CONTRIB_META_MAGIC;
	hdr->version = SIFT_CONTRIB_META_VER;
	hdr->fanout = SIFT_CONTRIB_FANOUT;
	hdr->level = level;
	hdr->nchildren = (uint32) nchildren;
	hdr->ncubes = (uint32) spec->plan.ncubes;
	hdr->nmeasures = (uint32) spec->plan.cube[0].nmeasures;
	hdr->stream_caps = stream_caps;
	memcpy(hdr->meas_caps, spec->stream_caps.meas_flags, sizeof(hdr->meas_caps));
	hdr->self = (SiftPreaggContribDesc) {
		.logical_id = logical_id,
		.derived_gen = derived_gen,
		.src_gen_lo = children[0].src_gen_lo,
		.src_gen_hi = children[nchildren - 1].src_gen_hi,
		.cube_mask = cube_mask,
		.stream_caps = stream_caps,
		.child_count = (uint32) nchildren,
		.level = level,
		.block_ref = block_ref,
		.nbytes = nbytes,
		.key_lo = *key_lo,
		.key_hi = *key_hi
	};
	for (int i = 0; i < nchildren; i++)
		out[i] = (SiftPreaggContribChild) {
			.logical_id = children[i].rec.link.src_gen,
			.derived_gen = children[i].rec.link.derived_gen,
			.src_gen_lo = children[i].src_gen_lo,
			.src_gen_hi = children[i].src_gen_hi,
			.block_ref = children[i].rec.part.header_blk,
			.stream_caps = children[i].stream_caps,
			.key_lo = children[i].key_lo,
			.key_hi = children[i].key_hi
		};
	*out_len = (uint64) total;
	return buf;
}

static bool
read_contrib_children(Relation index, const SiftPart *part, SiftPreaggContribChild **out_children, int *out_n)
{
	uint64		len = 0;
	char	   *raw;
	const SiftPreaggContribSecHdr *hdr;

	*out_children = NULL;
	*out_n = 0;
	if (sift_part_section(part, SEC_PREAGG_CONTRIB) == NULL)
		return false;
	raw = sift_part_read_section(index, part, SEC_PREAGG_CONTRIB, &len);
	if (raw == NULL || len < sizeof(SiftPreaggContribSecHdr))
		return false;
	hdr = (const SiftPreaggContribSecHdr *) raw;
	if (hdr->magic != SIFT_CONTRIB_META_MAGIC || hdr->version != SIFT_CONTRIB_META_VER ||
		hdr->nchildren > SIFT_CONTRIB_FANOUT ||
		len != sizeof(SiftPreaggContribSecHdr) + (uint64) hdr->nchildren * sizeof(SiftPreaggContribChild))
		return false;
	*out_n = (int) hdr->nchildren;
	*out_children = palloc_array(SiftPreaggContribChild, Max(*out_n, 1));
	if (*out_n > 0)
		memcpy(*out_children, raw + sizeof(SiftPreaggContribSecHdr), (Size) (*out_n) * sizeof(SiftPreaggContribChild));
	return true;
}

static bool
union_contrib_dict(Relation index, int leaf, ContribDictInput *inputs, int n, bool image, SiftDictEnc **out)
{
	const SiftPart *parts[SIFT_CONTRIB_FANOUT] = {0};
	const uint32 *codes[SIFT_CONTRIB_FANOUT] = {0};

	for (int p = 0; p < n; p++)
		parts[p] = inputs[p].part;
	if (!sift_preagg_union_part_dicts(index, leaf, parts, n, image, out, codes))
		return false;
	for (int p = 0; p < n; p++)
		inputs[p].codes[leaf] = codes[p];
	return true;
}

static bool
build_contrib_node(Relation index, const SiftPreaggIndexSpec *spec, const SiftDerivedLedger *previous,
				   SiftDerivedBuild *build, SiftUncommittedGuard *guard, uint32 level, uint32 ordinal, bool is_root,
				   const ContribNodeRef *children, int nchildren, const SiftDerivedRecord *prev_match,
				   ContribNodeRef *out_node)
{
	const int	ncols = spec->plan.ncols;
	const uint64 logical_id = is_root ? SIFT_DERIVED_GLOBAL_GEN : sift_contrib_node_gen(level, ordinal);
	const uint64 chash = contrib_children_hash(children, nchildren);
	const uint32 cube_mask = spec->plan.ncubes >= 32 ? ~UINT32_C(0) : (UINT32_C(1) << spec->plan.ncubes) - 1;
	const uint32 stream_caps = spec->stream_caps.summary_flags | SIFT_PSTREAM_ADDITIVE;
	SiftSecInput sec[3] = {{.tag = SEC_PREAGG}};
	int			nsections = 1;
	uint64		total_rows = 0;
	SiftPreaggKeyBound key_lo = {0},
				key_hi = {0};
	bool		patched = false;
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext cx;

#ifdef SIFT_TESTING
	if (sift_test_fail_contrib_level > 0 && level >= (uint32) sift_test_fail_contrib_level)
		return false;
#endif
	cx = sift_mem_allocset_create(outer, "sift contrib node build");

	sift_phase_visit(sift_resource_id(col_derived_stream, merge_opened_parts_visits, count));
	MemoryContextSwitchTo(cx);
	for (int i = 0; i < nchildren; i++)
		total_rows += children[i].rec.part.nrows;

	if (prev_match != NULL && previous != NULL)
	{
		const SiftPart *prior_part = sift_part_open_desc(index, &prev_match->part, SIFT_DERIVED_PART_ID);
		SiftPreaggContribChild *pchildren = NULL;
		int			pn = 0;

		if (read_contrib_children(index, prior_part, &pchildren, &pn) && pn > 0)
		{
			const SiftPart *retired_parts[SIFT_CONTRIB_FANOUT];
			const SiftPart *added_parts[SIFT_CONTRIB_FANOUT];
			int			nret = 0,
						nadd = 0;
			bool		diff_ok = true;

			for (int i = 0; i < pn; i++)
			{
				bool		kept = false;

				for (int j = 0; j < nchildren; j++)
					if (children[j].rec.link.src_gen == pchildren[i].logical_id &&
						children[j].rec.link.derived_gen == pchildren[i].derived_gen)
					{
						kept = true;
						break;
					}
				if (!kept)
				{
					const SiftDerivedRecord *old_rec = sift_derived_record(previous, pchildren[i].logical_id);

					if (old_rec == NULL || old_rec->link.derived_gen != pchildren[i].derived_gen ||
						nret >= SIFT_CONTRIB_FANOUT)
					{
						diff_ok = false;
						break;
					}
					retired_parts[nret++] = sift_part_open_desc(index, &old_rec->part, SIFT_DERIVED_PART_ID);
				}
			}
			for (int j = 0; diff_ok && j < nchildren; j++)
			{
				bool		existed = false;

				for (int i = 0; i < pn; i++)
					if (pchildren[i].logical_id == children[j].rec.link.src_gen &&
						pchildren[i].derived_gen == children[j].rec.link.derived_gen)
					{
						existed = true;
						break;
					}
				if (!existed)
				{
					if (nadd >= SIFT_CONTRIB_FANOUT) { diff_ok = false; break; }
					added_parts[nadd++] = sift_part_open_desc(index, &children[j].rec.part, SIFT_DERIVED_PART_ID);
				}
			}
			if (diff_ok && nret == 0 && nadd > 0 && 1 + nadd < nchildren)
			{
				const int	nm = 1 + nadd;
				ContribDictInput inputs[SIFT_CONTRIB_FANOUT + 1];
				SiftPreaggMergePart parts[SIFT_CONTRIB_FANOUT + 1];
				SiftDictEnc **dicts = palloc0_array(SiftDictEnc *, ncols);
				const SiftPreaggMergeDicts merge_dicts = {.base = (const SiftDictEnc *const *) dicts, .ncols = ncols};
				bool		mok = true;

				for (int i = 0; i < nm; i++)
				{
					const SiftPart *sp = i == 0 ? prior_part : added_parts[i - 1];

					inputs[i] = (ContribDictInput) {.part = sp, .codes = palloc0_array(const uint32 *, ncols)};
					parts[i] = (SiftPreaggMergePart) {
						.rel = index, .part = sift_preagg_part_open(index, sp),
						.remap = contrib_remap_code, .remap_arg = &inputs[i]
					};
					if (parts[i].part == NULL) { mok = false; break; }
				}
				for (int leaf = -1; mok && (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
					mok = union_contrib_dict(index, leaf, inputs, nm, bms_is_member(leaf, spec->image_leaves), &dicts[leaf]);
				if (mok && (sec[0].data = sift_preagg_merge_parts(parts, nm, SIFT_PREAGG_PART, &merge_dicts, &sec[0].len)) != NULL)
				{
					SiftPartBuf dictsec = sift_dicts_section(merge_dicts.base, ncols, 0, NULL);

					patched = true;
					sift_stat_add(SIFT_STAT_GLOBAL_ROLLUP_INPUTS, nm);
					SIFT_PREAGG_STAT_ADD(contrib_children_merged, nm);
					if (dictsec.len > 0)
						sec[nsections++] = (SiftSecInput) {.tag = SEC_DICTS, .data = dictsec.data, .len = dictsec.len};
				}
			}
			else if (diff_ok && (stream_caps & SIFT_PSTREAM_MERGE_ONLY) == 0 &&
					 (nret > 0 || nadd > 0) && nret + nadd < nchildren)
			{
				sec[0].data = sift_preagg_contrib_patch_parts(index, prior_part, retired_parts, nret,
															  added_parts, nadd, &sec[0].len);
				if (sec[0].data != NULL)
				{
					patched = true;
					sift_stat_add(SIFT_STAT_GLOBAL_ROLLUP_INPUTS, nret + nadd);
					SIFT_PREAGG_STAT_ADD(contrib_children_merged, nret + nadd);
					if (sift_part_section(prior_part, SEC_DICTS) != NULL)
					{
						uint64		dlen = 0;
						void	   *ddata = sift_part_read_section(index, prior_part, SEC_DICTS, &dlen);

						if (ddata != NULL && dlen > 0)
						{
							Assert(nsections < lengthof(sec));
							sec[nsections++] = (SiftSecInput) {.tag = SEC_DICTS, .data = ddata, .len = dlen};
						}
					}
				}
			}
		}
	}

	if (!patched)
	{
		ContribDictInput inputs[SIFT_CONTRIB_FANOUT];
		SiftPreaggMergePart parts[SIFT_CONTRIB_FANOUT];
		SiftDictEnc **dicts = palloc0_array(SiftDictEnc *, ncols);
		const SiftPreaggMergeDicts merge_dicts = {.base = (const SiftDictEnc *const *) dicts, .ncols = ncols};
		SiftPartBuf dictsec;

		if (build->budget > 0)
		{
			const uint64 limit = build->budget / 8;
			const uint64 fixed = sizeof(ContribDictInput) + sizeof(SiftPreaggMergePart) + sizeof(SiftPreaggPart) +
				sizeof(SiftPart) + (uint64) ncols * sizeof(uint32 *);
			uint64		largest = 0;

			for (int i = 0; i < nchildren; i++)
				largest = Max(largest, children[i].rec.part.nbytes);
			if ((uint64) nchildren * (fixed + Max(largest, 2 * BLCKSZ)) > limit)
				goto fail;
		}
#ifdef SIFT_TESTING
		sift_merge_width = Max(sift_merge_width, (uint64) nchildren);
#endif

		for (int i = 0; i < nchildren; i++)
		{
			const SiftPart *sp = sift_part_open_desc(index, &children[i].rec.part, SIFT_DERIVED_PART_ID);
			const SiftPreaggPart *pp = sift_preagg_part_open(index, sp);

			if (pp == NULL)
				goto fail;
			inputs[i] = (ContribDictInput) {.part = sp, .codes = palloc0_array(const uint32 *, ncols)};
			parts[i] = (SiftPreaggMergePart) {.rel = index, .part = pp, .remap = contrib_remap_code, .remap_arg = &inputs[i]};
		}
		for (int leaf = -1; (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
			if (!union_contrib_dict(index, leaf, inputs, nchildren, bms_is_member(leaf, spec->image_leaves), &dicts[leaf]))
				goto fail;
		sec[0].data = sift_preagg_merge_parts(parts, nchildren, SIFT_PREAGG_PART, &merge_dicts, &sec[0].len);
		if (sec[0].data == NULL)
			goto fail;
		sift_stat_add(SIFT_STAT_GLOBAL_ROLLUP_INPUTS, nchildren);
		SIFT_PREAGG_STAT_ADD(contrib_children_merged, nchildren);
		dictsec = sift_dicts_section(merge_dicts.base, ncols, 0, NULL);
		if (dictsec.len > 0)
		{
			Assert(nsections < lengthof(sec));
			sec[nsections++] = (SiftSecInput) {.tag = SEC_DICTS, .data = dictsec.data, .len = dictsec.len};
		}
	}

	{
		SiftPartIn	in = {.part_id = SIFT_DERIVED_PART_ID, .level = 1, .ncols = ncols,
			.nrows = total_rows, .ngranules = 1, .sections = sec, .nsections = nsections,
			.inline_extent_cap = -1, .compress_sections = true};
		SiftDerivedRecord rec = {0};
		uint64		contrib_len = 0;
		void	   *contrib_data;

		in.part_gen = rec.link.derived_gen = sift_manifest_new_gen(index, 1);
		contrib_data = serialize_contrib_sec(spec, level, logical_id, rec.link.derived_gen,
											 InvalidBlockNumber, 0, children, nchildren,
											 &key_lo, &key_hi, cube_mask, stream_caps, &contrib_len);
		Assert(in.nsections < lengthof(sec));
		sec[in.nsections++] = (SiftSecInput) {.tag = SEC_PREAGG_CONTRIB, .data = contrib_data, .len = contrib_len};
		rec.part = sift_part_write(index, &in);
		SIFT_PREAGG_STAT_ADD(payload_bytes_written, rec.part.nbytes);
		sift_uncommitted_guard_track_part(guard, &rec.part, SIFT_DERIVED_PART_ID);
		rec.link.src_gen = logical_id;
		rec.link.src_dv_gen = chash;
		rec.link.src_ndead = (level << 16) | (uint32) nchildren;
		rec.link.flags = SIFT_DERIVED_CONTRIB_NODE;
		rec.granule = stream_caps;
		rec.payload_slice = 0;
		rec.lookup_stamp[0].lineage = children[0].src_gen_lo;
		rec.lookup_stamp[1].lineage = children[nchildren - 1].src_gen_hi;
		{
			SiftPart   *written = sift_part_open_desc(index, &rec.part, SIFT_DERIVED_PART_ID);
			const SiftPreaggPart *pa = sift_preagg_part_open(index, written);
			bool		has_keys = extract_part_key_bounds(index, pa, &key_lo, &key_hi);

			*out_node = (ContribNodeRef) {
				.rec = rec,
				.src_gen_lo = children[0].src_gen_lo,
				.src_gen_hi = children[nchildren - 1].src_gen_hi,
				.stream_caps = stream_caps,
				.key_lo = key_lo,
				.key_hi = key_hi,
				.has_keys = has_keys
			};
		}
	}
	MemoryContextSwitchTo(outer);
	MemoryContextDelete(cx);
	return true;
fail:
	MemoryContextSwitchTo(outer);
	MemoryContextDelete(cx);
	return false;
}

static void
tree_out_push(SiftContribTreeOut *out, const SiftDerivedRecord *rec, bool carried)
{
	if (out->nnodes == out->cap)
	{
		const int	max_nodes = (int) (MaxAllocSize / sizeof(SiftDerivedRecord));

		out->cap = Min(Max(out->cap * 2, 16), max_nodes);
		out->nodes = out->nodes != NULL ? repalloc_array(out->nodes, SiftDerivedRecord, out->cap) :
			palloc_array(SiftDerivedRecord, out->cap);
		out->carried = out->carried != NULL ? repalloc_array(out->carried, bool, out->cap) :
			palloc_array(bool, out->cap);
	}
	out->nodes[out->nnodes] = *rec;
	out->carried[out->nnodes] = carried;
	out->nnodes++;
}

static bool
prev_node_matches_bucket(const SiftDerivedRecord *prev, const ContribNodeRef *children, int n)
{
	if (prev == NULL || !sift_derived_is_contrib_node(prev))
		return false;
	return sift_contrib_node_nchildren(prev) == (uint32) n &&
		prev->lookup_stamp[0].lineage == children[0].src_gen_lo &&
		prev->lookup_stamp[1].lineage == children[n - 1].src_gen_hi &&
		prev->link.src_dv_gen == contrib_children_hash(children, n);
}

bool
sift_preagg_contrib_tree_build(Relation index, const SiftPreaggIndexSpec *spec,
							   const SiftDerivedLedger *previous, SiftDerivedBuild *build,
							   const SiftDerivedRecord *leaves, int nleaves,
							   SiftContribTreeOut *out)
{
	MemoryContext outer = CurrentMemoryContext;
	SiftUncommittedGuard tree_guard;
	SiftDerivedRecord *prev_lvl[SIFT_CONTRIB_MAX_LEVELS + 1] = {0};
	int			prev_cnt[SIFT_CONTRIB_MAX_LEVELS + 1] = {0};
	int			prev_cap[SIFT_CONTRIB_MAX_LEVELS + 1] = {0};
	SiftDerivedRecord prev_root = {0};
	bool		has_prev_root = false;
	ContribNodeRef *cur;
	int			ncur = nleaves;
	volatile bool ok = false;

	memset(out, 0, sizeof(*out));
	if (nleaves <= 1)
		return false;
	sift_phase_visit(sift_resource_id(col_derived_stream, global_merge_visits, count));

	sift_uncommitted_guard_init(&tree_guard, index);
	PG_TRY();
	{
		MemoryContext cx = sift_mem_allocset_create(outer, "sift contrib tree");

		MemoryContextSwitchTo(cx);
		if (previous != NULL)
		{
			for (int i = sift_derived_lower(previous, SIFT_DERIVED_CONTRIB_GEN_BASE); i < previous->n; i++)
			{
				SiftDerivedRecord item;
				const SiftDerivedRecord *r = sift_derived_get(previous, i, &item);

				if (!sift_derived_is_contrib_node(r))
					continue;
				if (r->link.src_gen == SIFT_DERIVED_GLOBAL_GEN)
				{
					const uint32 rlvl = sift_contrib_node_level(r);

					prev_root = *r;
					has_prev_root = true;
					if (rlvl >= 1 && rlvl <= SIFT_CONTRIB_MAX_LEVELS && prev_cnt[rlvl] == 0)
					{
						prev_cap[rlvl] = 4;
						prev_lvl[rlvl] = palloc_array(SiftDerivedRecord, prev_cap[rlvl]);
						prev_lvl[rlvl][prev_cnt[rlvl]++] = *r;
					}
				}
				else
				{
					const uint32 lvl = sift_contrib_node_level(r);

					if (lvl >= 1 && lvl <= SIFT_CONTRIB_MAX_LEVELS)
					{
						if (prev_cnt[lvl] == prev_cap[lvl])
						{
							prev_cap[lvl] = Max(prev_cap[lvl] * 2, 16);
							prev_lvl[lvl] = prev_lvl[lvl] != NULL ?
								repalloc_array(prev_lvl[lvl], SiftDerivedRecord, prev_cap[lvl]) :
								palloc_array(SiftDerivedRecord, prev_cap[lvl]);
						}
						prev_lvl[lvl][prev_cnt[lvl]++] = *r;
					}
				}
			}
		}

		cur = palloc0_array(ContribNodeRef, nleaves);
		for (int i = 0; i < nleaves; i++)
			cur[i] = (ContribNodeRef) {
				.rec = leaves[i],
				.src_gen_lo = leaves[i].link.src_gen,
				.src_gen_hi = leaves[i].link.src_gen,
				.stream_caps = spec->stream_caps.summary_flags | SIFT_PSTREAM_ADDITIVE
			};

		for (uint32 lvl = 1; lvl <= SIFT_CONTRIB_MAX_LEVELS; lvl++)
		{
			int			max_buckets = (ncur + SIFT_CONTRIB_FANOUT - 1) / SIFT_CONTRIB_FANOUT + prev_cnt[lvl] + 1;
			int		   *b_start = palloc_array(int, max_buckets);
			int		   *b_len = palloc_array(int, max_buckets);
			const SiftDerivedRecord **b_prev = palloc0_array(const SiftDerivedRecord *, max_buckets);
			int			nbuckets = 0;
			int			ci = 0,
						pi = 0;
			ContribNodeRef *next;

			if (ncur <= SIFT_CONTRIB_FANOUT)
			{
				b_start[0] = 0;
				b_len[0] = ncur;
				b_prev[0] = (has_prev_root && sift_contrib_node_level(&prev_root) == lvl) ? &prev_root : NULL;
				nbuckets = 1;
			}
			else while (ci < ncur)
			{
				const SiftDerivedRecord *pm = NULL;
				int			len = 0;

				while (pi < prev_cnt[lvl] && prev_lvl[lvl][pi].lookup_stamp[1].lineage < cur[ci].src_gen_lo)
					pi++;
				if (pi < prev_cnt[lvl] && cur[ci].src_gen_lo <= prev_lvl[lvl][pi].lookup_stamp[1].lineage)
				{
					const uint64 fence_hi = prev_lvl[lvl][pi].lookup_stamp[1].lineage;
					const bool	is_last_prev = (pi + 1 == prev_cnt[lvl]);

					/* Rightmost bucket absorbs appended children up to fanout so repeated appends stay balanced. */
					while (ci + len < ncur && len < SIFT_CONTRIB_FANOUT &&
						   (is_last_prev || cur[ci + len].src_gen_hi <= fence_hi))
						len++;
					if (len > 0)
					{
						pm = &prev_lvl[lvl][pi];
						pi++;
					}
					else
					{
						len = Min(SIFT_CONTRIB_FANOUT, ncur - ci);
						pi++;
					}
				}
				else
					len = Min(SIFT_CONTRIB_FANOUT, ncur - ci);

				b_start[nbuckets] = ci;
				b_len[nbuckets] = len;
				b_prev[nbuckets] = pm;
				nbuckets++;
				ci += len;
			}

			if (nbuckets == 1 && has_prev_root && sift_contrib_node_level(&prev_root) == lvl)
				b_prev[0] = &prev_root;

			next = palloc0_array(ContribNodeRef, nbuckets);
			for (int b = 0; b < nbuckets; b++)
			{
				const bool	is_root = nbuckets == 1;
				const ContribNodeRef *children = cur + b_start[b];
				const int	nch = b_len[b];
				const SiftDerivedRecord *pm = b_prev[b];

				CHECK_FOR_INTERRUPTS();
				if (prev_node_matches_bucket(pm, children, nch))
				{
					SiftDerivedRecord kept = *pm;

					kept.link.src_gen = is_root ? SIFT_DERIVED_GLOBAL_GEN : sift_contrib_node_gen(lvl, (uint32) b);
					next[b] = (ContribNodeRef) {
						.rec = kept,
						.src_gen_lo = children[0].src_gen_lo,
						.src_gen_hi = children[nch - 1].src_gen_hi,
						.stream_caps = kept.granule
					};
					MemoryContextSwitchTo(outer);
					tree_out_push(out, &kept, true);
					MemoryContextSwitchTo(cx);
				}
				else
				{
					if (!build_contrib_node(index, spec, previous, build, &tree_guard, lvl, (uint32) b, is_root,
											children, nch, pm, &next[b]))
						goto done_try;
					MemoryContextSwitchTo(outer);
					tree_out_push(out, &next[b].rec, false);
					MemoryContextSwitchTo(cx);
				}
			}

			if (nbuckets == 1)
			{
				ok = true;
				break;
			}
			cur = next;
			ncur = nbuckets;
		}

done_try:
		MemoryContextSwitchTo(outer);
		MemoryContextDelete(cx);
		if (ok)
			sift_uncommitted_guard_transfer(&build->guard, &tree_guard);
	}
	PG_CATCH();
	{
		sift_uncommitted_guard_rethrow(&tree_guard, false);
	}
	PG_END_TRY();
	if (!ok)
	{
		sift_uncommitted_guard_finish(&tree_guard, false);
		if (out->nodes != NULL)
			pfree(out->nodes);
		if (out->carried != NULL)
			pfree(out->carried);
		memset(out, 0, sizeof(*out));
	}
	return ok;
}

bool
sift_preagg_record_mergeable(const SiftDerivedRecord *r)
{
	return r != NULL && r->link.derived_gen != 0 &&
		!(r->link.flags & (SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BASE_DICT_REF |
						   SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV |
						   SIFT_DERIVED_RETAINED | SIFT_DERIVED_BATCH_CD));
}

void
sift_preagg_mark_global_members(SiftDerivedBuild *build, bool mark_members, bool skip_synthetic)
{
	SiftDerivedLedger *current = &build->ledger;
	SiftSpool  *updated = current->output != NULL ? sift_spool_budget(build->budget / 16) : NULL;
	SiftDerivedRecord item;

	sift_phase_visit(sift_resource_id(col_derived_stream, preagg_mark_global_members_visits, count));
	for (int i = 0; i < current->n; i++)
	{
		SiftDerivedRecord *r = sift_derived_get(current, i, &item);

		r->link.flags &= ~SIFT_DERIVED_GLOBAL_MEMBER;
		if (mark_members && (!skip_synthetic || !sift_derived_is_synthetic_gen(r->link.src_gen)) &&
			sift_preagg_record_mergeable(r))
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
}

bool
sift_preagg_contrib_tree_finish(Relation index, const SiftPreaggIndexSpec *spec,
								const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	SiftDerivedLedger *current = &build->ledger;
	SiftDerivedRecord *leaves = palloc_array(SiftDerivedRecord, current->n);
	SiftDerivedRecord item;
	int			nleaves = 0;
	bool		done = false;

	sift_phase_visit(sift_resource_id(col_derived_stream, contrib_tree_finish_visits, count));
	for (int i = 0; i < current->n; i++)
	{
		const SiftDerivedRecord *r = sift_derived_get(current, i, &item);

		if (!sift_derived_is_synthetic_gen(r->link.src_gen) && sift_preagg_record_mergeable(r))
			leaves[nleaves++] = *r;
	}
	if (nleaves > 1)
	{
		SiftContribTreeOut tree = {0};

		if (sift_preagg_contrib_tree_build(index, spec, previous, build, leaves, nleaves, &tree))
		{
			sift_preagg_mark_global_members(build, true, true);
			for (int i = 0; i < tree.nnodes; i++)
			{
				if (tree.carried[i])
					sift_derived_append_carried(build, &tree.nodes[i]);
				else
					sift_derived_append(build, &tree.nodes[i]);
			}
			if (current->output != NULL)
				sift_spool_rewind(current->output->records);
			done = true;
		}
		else
			SIFT_PREAGG_STAT_ADD(contrib_tree_fallbacks, 1);
	}
	pfree(leaves);
	return done;
}
