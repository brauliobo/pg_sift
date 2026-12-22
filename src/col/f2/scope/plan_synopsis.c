/*
 * col/f2/scope/plan_synopsis.c - Format 2.5 optional Block 0 planner summary
 * synopsis for sift_scope (SIFT_F25_SCOPE_SYNOPSIS, bit 61).
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/scope/plan_synopsis.h"
#include "col/f2/cube/access.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/scope.h"
#include "core/catalog.h"
#include "core/hash.h"
#include "core/page_io.h"

#define SCOPE_SYN_CRC_FROM offsetof(SiftScopePlanSynopsisHdr, derived_link_gen)

static inline void
bloom_add(uint64 bloom[8], int64 key)
{
	const uint64 h1 = sift_fmix64((uint64) key);
	const uint64 h2 = sift_fmix64(h1 ^ UINT64CONST(0x9E3779B97F4A7C15));
	const uint32 b1 = (uint32) (h1 & 511U);
	const uint32 b2 = (uint32) (h2 & 511U);

	bloom[b1 >> 6] |= UINT64CONST(1) << (b1 & 63U);
	bloom[b2 >> 6] |= UINT64CONST(1) << (b2 & 63U);
}

static inline bool
bloom_test(const uint64 bloom[8], int64 key)
{
	const uint64 h1 = sift_fmix64((uint64) key);
	const uint64 h2 = sift_fmix64(h1 ^ UINT64CONST(0x9E3779B97F4A7C15));
	const uint32 b1 = (uint32) (h1 & 511U);
	const uint32 b2 = (uint32) (h2 & 511U);

	return ((bloom[b1 >> 6] >> (b1 & 63U)) & 1U) != 0 &&
		((bloom[b2 >> 6] >> (b2 & 63U)) & 1U) != 0;
}

static int
cmp_u64_asc(const void *a, const void *b)
{
	const uint64 la = *(const uint64 *) a;
	const uint64 lb = *(const uint64 *) b;

	return la < lb ? -1 : (la > lb ? 1 : 0);
}

static int
cmp_top_by_rows_desc(const void *a, const void *b)
{
	const SiftScopePlanSynopsisKey *la = (const SiftScopePlanSynopsisKey *) a;
	const SiftScopePlanSynopsisKey *lb = (const SiftScopePlanSynopsisKey *) b;

	if (la->row_count != lb->row_count)
		return la->row_count > lb->row_count ? -1 : 1;
	return la->scope_key < lb->scope_key ? -1 : (la->scope_key > lb->scope_key ? 1 : 0);
}

static int
cmp_top_by_key_asc(const void *a, const void *b)
{
	const SiftScopePlanSynopsisKey *la = (const SiftScopePlanSynopsisKey *) a;
	const SiftScopePlanSynopsisKey *lb = (const SiftScopePlanSynopsisKey *) b;

	return la->scope_key < lb->scope_key ? -1 : (la->scope_key > lb->scope_key ? 1 : 0);
}

static const SiftDerivedRecord *
find_scope_root_record(const SiftDerivedLedger *ledger)
{
	if (ledger == NULL || ledger->records == NULL || ledger->n <= 0)
		return NULL;
	for (int i = 0; i < ledger->n; i++)
	{
		if (ledger->records[i].link.src_gen == 1 &&
			ledger->records[i].link.derived_gen != 0 &&
			(ledger->records[i].part.flags & SIFT_PART_FLAG_SCOPE) != 0 &&
			ledger->records[i].part.header_blk != InvalidBlockNumber)
			return &ledger->records[i];
	}
	return NULL;
}

bool
sift_scope_plan_synopsis_build(Relation index, const SiftDerivedLedger *ledger,
							   SiftScopePlanSynopsis *out)
{
	const SiftDerivedRecord *root;
	SiftManifestScopeRef ref;
	SiftScopeMeta meta;
	MemoryContext scratch;
	MemoryContext old;

	memset(out, 0, sizeof(*out));
	if (index == NULL || ledger == NULL ||
		index->rd_rel->relam != sift_catalog()->scope_am ||
		!sift_f24_ext_write_allowed() ||
		sift_meta_resolve_minor(index) < SIFT_F2_FMT_2_4)
		return false;

	out->hdr.magic = SIFT_SCOPE_SYNOPSIS_MAGIC;
	out->hdr.version = SIFT_SCOPE_SYNOPSIS_VERSION;
	out->hdr.link_hdr = ledger->header;
	out->hdr.covered_base_rows = ledger->header.total_linked_rows;
	out->hdr.time_leaf = -1;
	out->hdr.ring_leaf[0] = out->hdr.ring_leaf[1] = out->hdr.ring_leaf[2] = -1;
	for (int d = 0; d < SIFT_SCOPE_LAYOUT_DIMS; d++)
		out->hdr.dim_leaf[d] = -1;

	if (ledger->header.derived_state != SIFT_DERIVED_READY)
		return true;

	root = find_scope_root_record(ledger);
	if (root == NULL)
		return true;

	scratch = AllocSetContextCreate(CurrentMemoryContext, "sift scope plan synopsis", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(scratch);

	ref = (SiftManifestScopeRef) {
		.flags = SIFT_SCOPEREF_ACTIVE,
		.header_blk = root->part.header_blk,
		.meta_gen = root->part.part_gen
	};
	sift_f2_scope_open_ref(index, &ref, &meta, SIFT_SMETA_OPEN_LAZY_TOPK);

	out->hdr.flags |= SIFT_SSYN_HAS_SUMMARY;
	out->hdr.summary_gen = root->part.part_gen;
	out->hdr.schema_hash = meta.hdr.schema_hash;
	out->hdr.total_granules = meta.hdr.total_granules;
	out->hdr.total_keys = meta.hdr.nkeys;
	out->hdr.njournals = Min(meta.hdr.njournals, (uint8) 3);
	memcpy(out->hdr.stamps, meta.hdr.stamps, sizeof(out->hdr.stamps));
	out->hdr.topk = meta.hdr.topk;
	out->hdr.time_leaf = meta.hdr.time_leaf;

	if ((meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && meta.entity_month.len > 0)
	{
		out->hdr.flags |= SIFT_SSYN_HAS_ENTITY_MONTH;
		if ((meta.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0)
			out->hdr.flags |= SIFT_SSYN_HAS_EM_DAY_MASKS;
	}
	if ((meta.hdr.flags & SIFT_SMETA_DSETS) != 0)
		out->hdr.flags |= SIFT_SSYN_HAS_DSETS;
	if ((meta.hdr.flags & SIFT_SMETA_MAP_MEAS) != 0 && meta.map_meas.n > 0)
		out->hdr.flags |= SIFT_SSYN_HAS_MAP_MEAS;
	if ((meta.hdr.flags & SIFT_SMETA_LIST_MEAS) != 0)
		out->hdr.flags |= SIFT_SSYN_HAS_LIST_MEAS;
	if ((meta.hdr.flags & SIFT_SMETA_LIST_CUBE) != 0 && meta.list_cube.len > 0)
		out->hdr.flags |= SIFT_SSYN_HAS_LIST_CUBE;
	if (meta.has_base_bins)
		out->hdr.flags |= SIFT_SSYN_HAS_BASE_BINS;
	if ((meta.hdr.flags & SIFT_SMETA_CLUSTERED) != 0)
		out->hdr.flags |= SIFT_SSYN_CLUSTERED;

	{
		const bool	base_bins_ok = !meta.has_base_bins ||
			(meta.base_bins.bin_meas & ~((UINT32_C(1) << SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS) - 1)) == 0;
		bool		layout_ok = (out->hdr.flags & (SIFT_SSYN_HAS_MAP_MEAS | SIFT_SSYN_HAS_LIST_CUBE)) == 0 &&
			base_bins_ok &&
			meta.ndims_meta <= SIFT_SCOPE_LAYOUT_DIMS &&
			meta.nrollups_meta <= SIFT_SCOPE_LAYOUT_ROLLUPS;

		if (meta.has_base_bins && base_bins_ok)
		{
			out->hdr.base_bin_meas = meta.base_bins.bin_meas;
			for (int m = 0; m < SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS; m++)
				if ((meta.base_bins.bin_meas >> m) & 1)
					memcpy(out->hdr.base_bin_cut[m], meta.base_bins.bin_cut[m],
						   sizeof(out->hdr.base_bin_cut[m]));
		}

		out->hdr.nrings = meta.hdr.time_leaf >= 0 ? (uint8) Max((int) meta.ntopk_rings, 1) : 0;
		if ((meta.hdr.flags & SIFT_SMETA_MULTI_TOPK) != 0)
		{
			SiftScopeTopKDesc desc = {0};

			out->hdr.flags |= SIFT_SSYN_MULTI_TOPK;
			memcpy(&desc, &meta.hdr.reserved[0], sizeof(desc));
			for (int q = 1; q < out->hdr.nrings && q < SIFT_SCOPE_TOPK_RINGS_CAP; q++)
				out->hdr.ring_leaf[q - 1] = desc.extra_leaf[q - 1];
		}

		if (layout_ok)
		{
			out->hdr.ndims = (uint8) meta.ndims_meta;
			for (uint16 d = 0; d < meta.ndims_meta; d++)
			{
				if (meta.dim_desc[d].kind == SIFT_SDIM_ARR_FLAGS || meta.dim_desc[d].leaf < 0)
				{
					layout_ok = false;
					break;
				}
				out->hdr.dim_leaf[d] = meta.dim_desc[d].leaf;
				out->hdr.dim_kind[d] = meta.dim_desc[d].kind;
			}
		}
		if (layout_ok)
		{
			out->hdr.nrollups = (uint8) meta.nrollups_meta;
			for (uint16 r = 0; r < meta.nrollups_meta; r++)
			{
				out->hdr.rollups[r].nd = meta.rollup_def[r].nd;
				memcpy(out->hdr.rollups[r].dim, meta.rollup_def[r].dim, sizeof(out->hdr.rollups[r].dim));
			}
			out->hdr.flags |= SIFT_SSYN_HAS_LAYOUT;
		}
		else
		{
			out->hdr.ndims = 0;
			out->hdr.nrollups = 0;
		}
	}

	if (meta.hdr.nkeys > 0)
	{
		const uint32 nkeys = meta.hdr.nkeys;
		const uint32 sample_n = Min(nkeys, 1024U);
		uint64	   *row_samples = palloc(sample_n * sizeof(uint64));
		uint32		nsamp = 0;
		uint32		ntop = 0;
		SiftScopePlanSynopsisKey top[SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS + 1];
		int64		kmin = PG_INT64_MAX;
		int64		kmax = PG_INT64_MIN;
		int64		tmin = PG_INT64_MAX;
		int64		tmax = PG_INT64_MIN;
		bool		has_time = false;

		for (uint32 i = 0; i < nkeys; i++)
		{
			SiftScopeL2Root rbuf;
			const SiftScopeL2Root *r = sift_scope_root_at(&meta, i, &rbuf);

			if (r == NULL)
				continue;
			bloom_add(out->hdr.key_bloom, r->scope_key);
			if (r->scope_key < kmin)
				kmin = r->scope_key;
			if (r->scope_key > kmax)
				kmax = r->scope_key;
			if (r->row_count > 0 && r->time_min <= r->time_max)
			{
				if (!has_time || r->time_min < tmin)
					tmin = r->time_min;
				if (!has_time || r->time_max > tmax)
					tmax = r->time_max;
				has_time = true;
			}
			if (nkeys <= sample_n || ((uint64) i * sample_n) % nkeys < sample_n)
			{
				if (nsamp < sample_n)
					row_samples[nsamp++] = r->row_count;
			}
			{
				const SiftScopePlanSynopsisKey cand = {
					.scope_key = r->scope_key,
					.row_count = r->row_count,
					.granule_count = r->l1_count,
					.member_count = r->member_count
				};

				if (ntop < SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS)
				{
					top[ntop++] = cand;
					if (ntop == SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS)
						qsort(top, ntop, sizeof(top[0]), cmp_top_by_rows_desc);
				}
				else if (cand.row_count > top[ntop - 1].row_count)
				{
					uint32		pos = ntop - 1;

					while (pos > 0 && cand.row_count > top[pos - 1].row_count)
					{
						top[pos] = top[pos - 1];
						pos--;
					}
					top[pos] = cand;
				}
			}
		}

		out->hdr.key_min = kmin <= kmax ? kmin : 0;
		out->hdr.key_max = kmin <= kmax ? kmax : 0;
		if (has_time)
		{
			out->hdr.day_min = tmin;
			out->hdr.day_max = tmax;
		}
		if (nsamp > 0)
		{
			qsort(row_samples, nsamp, sizeof(uint64), cmp_u64_asc);
			out->hdr.median_key_rows = row_samples[nsamp / 2];
			out->hdr.p90_key_rows = row_samples[(nsamp * 9) / 10];
		}
		if (ntop > 0)
		{
			qsort(top, ntop, sizeof(top[0]), cmp_top_by_key_asc);
			out->hdr.ntop_keys = (uint16) ntop;
			memcpy(out->top_keys, top, (Size) ntop * sizeof(top[0]));
		}
	}

	sift_scope_meta_close(&meta);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	return true;
}

void
sift_scope_plan_synopsis_apply(Page page, const SiftScopePlanSynopsis *syn, bool has_syn)
{
	SiftColMetaPageData *m = SIFT_COL_META(page);
	const Size	base_end = sift_col_meta_base_size(m);
	const Size	prev_size = m->common.struct_size;

	if (has_syn && syn != NULL && sift_f24_ext_write_allowed() &&
		m->common.format_minor >= SIFT_F2_FMT_2_4 &&
		syn->hdr.ntop_keys <= SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS)
	{
		const Size	syn_bytes = sift_scope_plan_synopsis_bytes(syn->hdr.ntop_keys);

		if (base_end + syn_bytes <= SIFT_PAGE_PAYLOAD)
		{
			SiftScopePlanSynopsis out;

			out.hdr = syn->hdr;
			if (syn->hdr.ntop_keys > 0)
				memcpy(out.top_keys, syn->top_keys, (Size) syn->hdr.ntop_keys * sizeof(out.top_keys[0]));
			out.hdr.derived_link_gen = m->derived_link_gen;
			out.hdr.derived_link_blk = m->derived_link_blk;
			out.hdr.nderived_links = m->nderived_links;
			out.hdr.covered_base_rows = m->total_rows;
			out.hdr.crc32c = sift_crc32c((const char *) &out + SCOPE_SYN_CRC_FROM,
										 syn_bytes - SCOPE_SYN_CRC_FROM);
			memcpy(SiftPageGetData(page) + base_end, &out, syn_bytes);
			if (prev_size > base_end + syn_bytes)
				memset(SiftPageGetData(page) + base_end + syn_bytes, 0, prev_size - (base_end + syn_bytes));
			m->common.compat_flags &= ~SIFT_META_TAIL_SYNOPSIS_MASK;
			m->common.compat_flags |= SIFT_F25_SCOPE_SYNOPSIS;
			sift_meta_seal(page, base_end + syn_bytes);
			return;
		}
	}
	m->common.compat_flags &= ~SIFT_F25_SCOPE_SYNOPSIS;
	if (prev_size > base_end)
		memset(SiftPageGetData(page) + base_end, 0, prev_size - base_end);
	sift_meta_seal(page, base_end);
}

bool
sift_scope_plan_synopsis_decode(const SiftColMetaPageData *meta, const void *tail, Size tail_len,
								SiftScopePlanSynopsis *out)
{
	SiftScopePlanSynopsisHdr hdr;
	Size		expected;
	uint32		crc;

	memset(out, 0, sizeof(*out));
	if (meta == NULL || (meta->common.compat_flags & SIFT_F25_SCOPE_SYNOPSIS) == 0 ||
		tail == NULL || tail_len < sizeof(hdr))
		return false;
	memcpy(&hdr, tail, sizeof(hdr));
	if (hdr.magic != SIFT_SCOPE_SYNOPSIS_MAGIC ||
		hdr.version != SIFT_SCOPE_SYNOPSIS_VERSION ||
		hdr.ntop_keys > SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS ||
		hdr.ndims > SIFT_SCOPE_LAYOUT_DIMS ||
		hdr.nrollups > SIFT_SCOPE_LAYOUT_ROLLUPS ||
		hdr.nrings > SIFT_SCOPE_TOPK_RINGS_CAP ||
		hdr.derived_link_gen != meta->derived_link_gen ||
		hdr.derived_link_blk != meta->derived_link_blk ||
		hdr.nderived_links != meta->nderived_links)
		return false;
	expected = sift_scope_plan_synopsis_bytes(hdr.ntop_keys);
	if (tail_len != expected)
		return false;
	crc = sift_crc32c((const char *) tail + SCOPE_SYN_CRC_FROM, tail_len - SCOPE_SYN_CRC_FROM);
	if (crc != hdr.crc32c)
		return false;
	out->hdr = hdr;
	if (hdr.ntop_keys > 0)
		memcpy(out->top_keys, (const char *) tail + sizeof(hdr),
			   (Size) hdr.ntop_keys * sizeof(out->top_keys[0]));
	return true;
}

SiftColMetaPageData
sift_scope_plan_synopsis_read_meta(Relation index, SiftScopePlanSynopsis *syn_out, bool *has_syn_out)
{
	SiftScopePlanSynopsis raw_syn;
	Size		tlen = 0;
	const SiftColMetaPageData meta = sift_col_meta_read_tail(index, &raw_syn, sizeof(raw_syn), &tlen);
	bool		ok = false;

	if (syn_out != NULL && tlen > 0)
		ok = sift_scope_plan_synopsis_decode(&meta, &raw_syn, tlen, syn_out);
	if (has_syn_out != NULL)
		*has_syn_out = ok;
	return meta;
}

const SiftScopePlanSynopsisKey *
sift_scope_plan_synopsis_find_key(const SiftScopePlanSynopsis *syn, int64 scope_key)
{
	uint32		lo = 0;
	uint32		hi = syn->hdr.ntop_keys;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (syn->top_keys[mid].scope_key == scope_key)
			return &syn->top_keys[mid];
		if (syn->top_keys[mid].scope_key < scope_key)
			lo = mid + 1;
		else
			hi = mid;
	}
	return NULL;
}

bool
sift_scope_plan_synopsis_may_have_key(const SiftScopePlanSynopsis *syn, int64 scope_key)
{
	if (syn->hdr.total_keys == 0)
		return false;
	if (sift_scope_plan_synopsis_find_key(syn, scope_key) != NULL)
		return true;
	if (syn->hdr.total_keys <= syn->hdr.ntop_keys)
		return false;
	if (scope_key < syn->hdr.key_min || scope_key > syn->hdr.key_max)
		return false;
	return bloom_test(syn->hdr.key_bloom, scope_key);
}

bool
sift_scope_plan_synopsis_fill_layout(Relation rel, Relation owner, const SiftF2Store *store,
									 int time_leaf, SiftF2ScopeLayout *dims_layout,
									 bool *has_base_bins, SiftScopeBaseBins *base_bins,
									 uint64 *summary_gen, int *topk, Bitmapset **rings)
{
	SiftScopePlanSynopsis syn;
	bool		has_syn = false;

	(void) sift_scope_plan_synopsis_read_meta(owner, &syn, &has_syn);
	if (!has_syn || (syn.hdr.flags & SIFT_SSYN_HAS_SUMMARY) == 0 ||
		(syn.hdr.flags & SIFT_SSYN_HAS_LAYOUT) == 0 ||
		syn.hdr.link_hdr.derived_state != SIFT_DERIVED_READY ||
		syn.hdr.link_hdr.base_relnumber != rel->rd_locator.relNumber ||
		syn.hdr.link_hdr.base_spc_oid != rel->rd_locator.spcOid ||
		syn.hdr.link_hdr.base_schema_hash != store->schema_hash ||
		(sift_f2s_is_table(store) && syn.hdr.schema_hash != store->schema->hash))
		return false;

	dims_layout->has_entity_month = (syn.hdr.flags & SIFT_SSYN_HAS_ENTITY_MONTH) != 0;
	dims_layout->has_em_day_masks = (syn.hdr.flags & SIFT_SSYN_HAS_EM_DAY_MASKS) != 0;
	dims_layout->has_dsets = (syn.hdr.flags & SIFT_SSYN_HAS_DSETS) != 0;
	dims_layout->ndims = syn.hdr.ndims;
	for (int d = 0; d < dims_layout->ndims; d++)
	{
		const int16 leaf = syn.hdr.dim_leaf[d];
		const SiftColDef *col;
		SiftScopeLayoutDim *ld;

		if (leaf < 0 || leaf >= store->ncols)
			return false;
		col = &store->schema->cols[leaf];
		ld = &dims_layout->dims[d];
		memset(ld, 0, sizeof(*ld));
		ld->col = col->attno;
		ld->path = col->path[0] != '\0' || col->parent >= 0 ? leaf + 1 : 0;
		ld->kind = syn.hdr.dim_kind[d];
	}
	dims_layout->nrollups = syn.hdr.nrollups;
	for (int r = 0; r < dims_layout->nrollups; r++)
		dims_layout->rollups[r] = syn.hdr.rollups[r];
	*summary_gen = syn.hdr.summary_gen;
	*topk = syn.hdr.topk;
	if (syn.hdr.nrings > 0 && time_leaf >= 0)
		*rings = bms_add_member(*rings, store->schema->cols[time_leaf].attno);
	for (int q = 1; q < syn.hdr.nrings && q < SIFT_SCOPE_TOPK_RINGS_CAP; q++)
		if (syn.hdr.ring_leaf[q - 1] >= 0 && syn.hdr.ring_leaf[q - 1] < store->ncols)
			*rings = bms_add_member(*rings, store->schema->cols[syn.hdr.ring_leaf[q - 1]].attno);
	dims_layout->ring_cols = *rings;
	if ((syn.hdr.flags & SIFT_SSYN_HAS_BASE_BINS) != 0)
	{
		*has_base_bins = true;
		base_bins->bin_meas = syn.hdr.base_bin_meas;
		for (int m = 0; m < SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS; m++)
			if ((base_bins->bin_meas >> m) & 1)
				memcpy(base_bins->bin_cut[m], syn.hdr.base_bin_cut[m], sizeof(base_bins->bin_cut[m]));
	}
	return true;
}
