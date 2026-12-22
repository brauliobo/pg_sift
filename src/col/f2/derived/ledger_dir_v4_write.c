#include "postgres.h"
#include "core/bounds.h"

#ifdef SIFT_HAVE_LZ4
#include <lz4.h>
#endif

#include "agg/order/bsort.h"
#include "col/f2/derived/ledger_dir_int.h"
#include "core/f2/chain_io.h"
#include "core/page_io.h"
#include "core/spool.h"

#define V4_FULL_PARTS_CAP 26

typedef struct V4LeafPack
{
	int						n;
	int						ncompact;
	int						nfull;
	int						nstamps;
	bool					lz4;
	Size					lz4_len;
	SiftDerivedSliceRecord	slices[V4_LEAF_LZ4_CAP];
	DerivedCompactPart		compact[V4_LEAF_LZ4_CAP];
	SiftPartDesc			full[V4_FULL_PARTS_CAP];
	SiftConnStamp			stamps[255][2];
	char					lz4_buf[V4_LEAF_PAYLOAD];
} V4LeafPack;

static void
v4_leaf_pack_reset(V4LeafPack *p)
{
	p->n = 0;
	p->ncompact = 0;
	p->nfull = 0;
	p->nstamps = 0;
	p->lz4 = false;
	p->lz4_len = 0;
}

static Size
v4_leaf_raw_bytes(int n, int ncompact, int nfull, int nstamps)
{
	return (Size) n * sizeof(SiftDerivedSliceRecord) +
		(Size) ncompact * sizeof(DerivedCompactPart) +
		(Size) nfull * sizeof(SiftPartDesc) +
		(Size) nstamps * LOOKUP_CERT_BYTES;
}

static Size
v4_leaf_pack_disk_bytes(const V4LeafPack *p)
{
	return p->lz4 ? p->lz4_len : v4_leaf_raw_bytes(p->n, p->ncompact, p->nfull, p->nstamps);
}

static bool
v4_part_is_zero(const SiftPartDesc *p)
{
	static const SiftPartDesc zero = {0};

	return memcmp(p, &zero, sizeof(*p)) == 0;
}

static bool
v4_stamps_nonzero(const SiftConnStamp stamps[2])
{
	static const SiftConnStamp zero[2] = {{0}, {0}};

	return memcmp(stamps, zero, sizeof(zero)) != 0;
}

static bool
v4_part_to_compact(const SiftDerivedRecord *r, DerivedCompactPart *cp)
{
	if (r->part.nrows > PG_UINT32_MAX || r->part.nbytes > PG_UINT32_MAX ||
		r->part.ngranules > PG_UINT16_MAX || r->part.section_flags > PG_UINT16_MAX ||
		r->part.part_gen != r->link.derived_gen)
		return false;

	DerivedCompactPart cand = {
		.header_blk = r->part.header_blk,
		.nbytes = (uint32) r->part.nbytes,
		.ngranules = (uint16) r->part.ngranules,
		.section_flags = (uint16) r->part.section_flags,
		.flags = r->part.flags,
		.level = r->part.level,
		.ext_flags = r->part.ext_flags
	};
	SiftPartDesc recon = {0};

	recon.part_gen = r->link.derived_gen;
	recon.level = cand.level;
	recon.ext_flags = cand.ext_flags;
	recon.flags = cand.flags;
	recon.header_blk = cand.header_blk;
	recon.dv_blk = InvalidBlockNumber;
	recon.col_delta_blk = InvalidBlockNumber;
	recon.dv_max_xid = InvalidFullTransactionId;
	recon.tid_min = UINT64_MAX;
	recon.nrows = (uint64) (uint32) r->part.nrows;
	recon.nbytes = (uint64) cand.nbytes;
	recon.ngranules = (uint32) cand.ngranules;
	recon.section_flags = (uint32) cand.section_flags;
	if ((recon.section_flags & SIFT_PART_DESC_EXACT_MASK) != 0 &&
		(recon.section_flags & SIFT_PART_DESC_VARIANT_EXC) == 0)
		recon.variant_exact_mask = UINT64_MAX;
	if (memcmp(&recon, &r->part, sizeof(recon)) != 0)
		return false;
	*cp = cand;
	return true;
}

static Size
v4_leaf_pack_serialize_raw(const V4LeafPack *p, char *dst)
{
	char	   *cur = dst;
	Size		sz;

	if (p->n > 0)
	{
		sz = (Size) p->n * sizeof(SiftDerivedSliceRecord);
		memcpy(cur, p->slices, sz);
		cur += sz;
	}
	if (p->ncompact > 0)
	{
		sz = (Size) p->ncompact * sizeof(DerivedCompactPart);
		memcpy(cur, p->compact, sz);
		cur += sz;
	}
	if (p->nfull > 0)
	{
		sz = (Size) p->nfull * sizeof(SiftPartDesc);
		memcpy(cur, p->full, sz);
		cur += sz;
	}
	if (p->nstamps > 0)
	{
		sz = (Size) p->nstamps * LOOKUP_CERT_BYTES;
		memcpy(cur, p->stamps, sz);
		cur += sz;
	}
	return (Size) (cur - dst);
}

static bool
v4_leaf_pack_try_lz4(V4LeafPack *p, Size max_payload)
{
#ifdef SIFT_HAVE_LZ4
	const Size	raw_len = v4_leaf_raw_bytes(p->n, p->ncompact, p->nfull, p->nstamps);
	char	   *raw = palloc(raw_len);
	int			clen;

	(void) v4_leaf_pack_serialize_raw(p, raw);
	clen = LZ4_compress_default(raw, p->lz4_buf, (int) raw_len, (int) max_payload);
	pfree(raw);
	if (clen > 0 && (Size) clen <= max_payload)
	{
		p->lz4 = true;
		p->lz4_len = (Size) clen;
		return true;
	}
#endif
	return false;
}

static bool
v4_leaf_pack_try_add(V4LeafPack *p, const SiftDerivedRecord *r, Size max_payload)
{
	const int	max_n =
#ifdef SIFT_HAVE_LZ4
		V4_LEAF_LZ4_CAP;
#else
		(int) V4_LEAF_CAP;
#endif

	if (p->n >= max_n)
		return false;

	const int	prev_n = p->n;
	const int	prev_ncompact = p->ncompact;
	const int	prev_nfull = p->nfull;
	const int	prev_nstamps = p->nstamps;
	uint16		part_slot = DERIVED_SLICE_NO_PART;
	uint16		slice_flags = 0;
	DerivedCompactPart cp;
	bool		add_compact = false;
	bool		add_full = false;
	bool		add_stamps = false;

	if (v4_stamps_nonzero(r->lookup_stamp))
	{
		int			st_idx = -1;

		for (int i = 0; i < p->nstamps; i++)
		{
			if (memcmp(p->stamps[i], r->lookup_stamp, LOOKUP_CERT_BYTES) == 0)
			{
				st_idx = i;
				break;
			}
		}
		if (st_idx < 0)
		{
			if (p->nstamps >= 255)
				return false;
			st_idx = p->nstamps;
			add_stamps = true;
		}
		slice_flags |= DERIVED_SLICE_HAS_STAMPS | (uint16) (st_idx << 8);
	}

	if (r->link.derived_gen == 0 && v4_part_is_zero(&r->part))
	{
		part_slot = DERIVED_SLICE_NO_PART;
	}
	else if (v4_part_to_compact(r, &cp))
	{
		int			c_idx = -1;

		for (int i = 0; i < p->ncompact; i++)
		{
			if (memcmp(&p->compact[i], &cp, sizeof(cp)) == 0)
			{
				c_idx = i;
				break;
			}
		}
		if (c_idx < 0)
		{
			c_idx = p->ncompact;
			add_compact = true;
		}
		part_slot = (uint16) c_idx;
	}
	else
	{
		int			f_idx = -1;

		for (int i = 0; i < p->nfull; i++)
		{
			if (memcmp(&p->full[i], &r->part, sizeof(r->part)) == 0)
			{
				f_idx = i;
				break;
			}
		}
		if (f_idx < 0)
		{
			if (p->nfull >= V4_FULL_PARTS_CAP)
				return false;
			f_idx = p->nfull;
			add_full = true;
		}
		part_slot = (uint16) f_idx;
		slice_flags |= DERIVED_SLICE_FULL_PART;
	}

	if (add_compact)
		p->compact[p->ncompact++] = cp;
	if (add_full)
		p->full[p->nfull++] = r->part;
	if (add_stamps)
		memcpy(p->stamps[p->nstamps++], r->lookup_stamp, LOOKUP_CERT_BYTES);
	p->slices[p->n++] = (SiftDerivedSliceRecord) {
		.src_gen = r->link.src_gen,
		.derived_gen = r->link.derived_gen,
		.src_dv_gen = r->link.src_dv_gen,
		.src_ndead = r->link.src_ndead,
		.flags = r->link.flags,
		.granule = r->granule,
		.payload_slice = r->payload_slice,
		.nrows_lo = (uint32) r->part.nrows,
		.part_slot = part_slot,
		.slice_flags = slice_flags
	};

	const Size	raw_len = v4_leaf_raw_bytes(p->n, p->ncompact, p->nfull, p->nstamps);

	if (raw_len <= max_payload && p->n <= (int) V4_LEAF_CAP)
	{
		p->lz4 = false;
		p->lz4_len = 0;
		return true;
	}
	if (v4_leaf_pack_try_lz4(p, max_payload))
		return true;

	p->n = prev_n;
	p->ncompact = prev_ncompact;
	p->nfull = prev_nfull;
	p->nstamps = prev_nstamps;
	return false;
}

static Size
v4_leaf_pack_emit(const V4LeafPack *p, char *dst)
{
	DerivedV4LeafHeader hdr = {
		.ncompact = (uint16) p->ncompact,
		.nfull = (uint16) p->nfull,
		.nstamps = (uint16) p->nstamps,
		.flags = p->lz4 ? V4_LEAF_FLAG_LZ4 : 0
	};

	memcpy(dst, &hdr, sizeof(hdr));
	if (p->lz4)
	{
		memcpy(dst + sizeof(hdr), p->lz4_buf, p->lz4_len);
		return sizeof(hdr) + p->lz4_len;
	}
	return sizeof(hdr) + v4_leaf_pack_serialize_raw(p, dst + sizeof(hdr));
}

static DirShape
v4_shape_of(int n, int leaves, int *end, int *prior)
{
	DirShape	shape = {
		.nrecords = n,
		.fan = (int) V4_BRANCH_CAP,
		.keyed = true,
		.v3 = true,
		.v4 = true,
		.end = end,
		.prior = prior,
		.levels = 1,
		.count = {leaves}
	};

	for (int k = 0;; k++)
	{
		shape.offset[k] = shape.npages;
		shape.npages += shape.count[k];
		if (shape.count[k] == 1)
			return shape;
		SIFT_INVARIANT(k + 1 < GRANULE_DIR_LEVELS, "granule directory levels fit the record limit");
		shape.count[k + 1] = (shape.count[k] + shape.fan - 1) / shape.fan;
		shape.levels++;
	}
}

static int
v4_leaf_start(const DirShape *shape, int at)
{
	return at == 0 ? 0 : shape->end[at - 1];
}

static int
v4_entry_count(const DirShape *shape, int level, int at)
{
	if (level == 0)
		return shape->end[at] - v4_leaf_start(shape, at);
	return Min(shape->fan, shape->count[level - 1] - at * shape->fan);
}

static bool
v4_range_fits(const SiftDerivedLedger *ledger, int from, int to, Size max_payload, V4LeafPack *pack)
{
	v4_leaf_pack_reset(pack);
	for (int i = from; i < to; i++)
	{
		SiftDerivedRecord item;

		sift_derived_get(ledger, i, &item);
		if (!v4_leaf_pack_try_add(pack, &item, max_payload))
			return false;
	}
	return true;
}

static DirShape
v4_layout(const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous, const DirShape *old, V4LeafPack *pack)
{
	const int	n = ledger->n;

	if (n == 0)
	{
		int		   *end = palloc_array(int, 1);

		end[0] = 0;
		return v4_shape_of(0, 1, end, NULL);
	}
	if (n <= V4_LEAF_LZ4_CAP && v4_range_fits(ledger, 0, n, V4_ROOT_LEAF_PAYLOAD, pack))
	{
		int		   *end = palloc_array(int, 1);

		end[0] = n;
		return v4_shape_of(n, 1, end, NULL);
	}

	const bool	have_old = previous != NULL && old->levels > 0 && old->v4 && previous->n > 0;
	int			cap = Max(8, (n + 15) / 16);
	/* check-memory: allow one boundary entry per V4 leaf page */
	int		   *end = palloc_array(int, cap);
	int		   *prior = palloc_array(int, cap);
	int			leaves = 0;
	int			start = 0;
	int			next = 0;
	int			match = -1;
	SiftDerivedRecord fence;

	if (have_old)
		sift_derived_get(previous, 0, &fence);
	v4_leaf_pack_reset(pack);

	for (int i = 0; i < n; i++)
	{
		SiftDerivedRecord item;
		int			equal = -1;

		sift_derived_get(ledger, i, &item);
		if (have_old)
		{
			while (next < old->count[0] && sift_derived_record_cmp(ledger, &item, &fence) >= 0)
			{
				if (sift_derived_record_cmp(ledger, &item, &fence) == 0)
					equal = next;
				if (++next < old->count[0])
					sift_derived_get(previous, v4_leaf_start(old, next), &fence);
			}
		}
		if (i > start && (equal >= 0 || !v4_leaf_pack_try_add(pack, &item, V4_LEAF_PAYLOAD)))
		{
			if (leaves == cap)
			{
				cap *= 2;
				end = repalloc_array(end, int, cap);
				prior = repalloc_array(prior, int, cap);
			}
			if (leaves > 0)
			{
				const int	prev_start = leaves == 1 ? 0 : end[leaves - 2];

				if (i - prev_start <= V4_LEAF_LZ4_CAP &&
					v4_range_fits(ledger, prev_start, i, V4_LEAF_PAYLOAD, pack))
				{
					end[leaves - 1] = i;
					prior[leaves - 1] = -1;
				}
				else
				{
					prior[leaves] = match;
					end[leaves++] = i;
				}
			}
			else
			{
				prior[leaves] = match;
				end[leaves++] = i;
			}
			start = i;
			v4_leaf_pack_reset(pack);
			SIFT_INVARIANT(v4_leaf_pack_try_add(pack, &item, V4_LEAF_PAYLOAD),
						   "a single SiftDerivedRecord must fit in a V4 leaf page");
		}
		else if (i == start)
		{
			SIFT_INVARIANT(v4_leaf_pack_try_add(pack, &item, V4_LEAF_PAYLOAD),
						   "first SiftDerivedRecord must fit in a V4 leaf page");
		}
		if (start == i)
			match = equal;
	}

	if (leaves == cap)
	{
		cap += 2;
		end = repalloc_array(end, int, cap);
		prior = repalloc_array(prior, int, cap);
	}
	if (leaves > 0)
	{
		const int	prev_start = leaves == 1 ? 0 : end[leaves - 2];
		const Size	lim = leaves == 1 ? V4_ROOT_LEAF_PAYLOAD : V4_LEAF_PAYLOAD;

		if (n - prev_start <= V4_LEAF_LZ4_CAP &&
			v4_range_fits(ledger, prev_start, n, lim, pack))
		{
			end[leaves - 1] = n;
			prior[leaves - 1] = -1;
		}
		else
		{
			prior[leaves] = match;
			end[leaves++] = n;
		}
	}
	else
	{
		prior[leaves] = match;
		end[leaves++] = n;
	}
	if (leaves == 1 && !v4_range_fits(ledger, 0, n, V4_ROOT_LEAF_PAYLOAD, pack))
	{
		const int	mid = n / 2;

		prior[0] = prior[1] = -1;
		end[0] = mid;
		end[1] = n;
		leaves = 2;
	}
	return v4_shape_of(n, leaves, end, prior);
}

typedef struct V4BranchWrite
{
	const SiftDerivedLedger *ledger;
	const DirShape *shape;
	const DerivedBranchEntry *seps;
	int			level;
	const int  *ordinals;
	SiftDerivedWatermark validated;
	uint64		epoch_digest;
	uint16		epoch_levels;
	uint32		epoch_pages;
	uint64		gen;
} V4BranchWrite;

static void
fill_v4_branch(char *image, int p, const BlockNumber *blocks, int nblocks, void *arg)
{
	const V4BranchWrite *w = arg;
	const int	at = w->ordinals[p];
	const int	n = v4_entry_count(w->shape, w->level, at);
	const bool	root = w->level == w->shape->levels - 1;
	const Size	extra = root ? sizeof(DerivedRootV4) : 0;
	const Size	bytes = (Size) n * sizeof(DerivedBranchEntry);
	GranuleDirPage *page;

	(void) blocks;
	(void) nblocks;
	sift_page_init_part(image, SIFT_PT_DERIVED_LINK, w->gen, 0);
	page = (GranuleDirPage *) SiftPageGetData(image);
	page->magic = DERIVED_DIR_V4_MAGIC;
	page->level = (uint16) w->level;
	page->n = (uint16) n;
	page->ordinal = root ? (uint32) w->shape->count[0] : (uint32) at;
	if (root)
	{
		DerivedRootV4 v4root;

		page->root = w->ledger->header;
		sift_derived_v4_encode_root(w->ledger, &w->validated, w->epoch_digest,
									w->epoch_levels, w->epoch_pages, &v4root);
		memcpy(page->entries, &v4root, sizeof(v4root));
	}
	if (n > 0)
		memcpy(page->entries + extra,
			   w->seps + w->shape->offset[w->level - 1] + at * w->shape->fan, bytes);
	SiftPageSetUsed(image, DIR_HEADER + extra + bytes);
	sift_page_seal(image);
}

typedef struct V4LeafBatch
{
	const SiftDerivedLedger *ledger;
	const V4LeafPack *packs;
	const uint32 *first_gen;
	bool		root;
	SiftDerivedWatermark validated;
	uint64		epoch_digest;
	uint16		epoch_levels;
	uint32		epoch_pages;
	uint64		gen;
} V4LeafBatch;

static void
fill_v4_leaf(char *image, int p, const BlockNumber *blocks, int nblocks, void *arg)
{
	const V4LeafBatch *b = arg;
	const V4LeafPack *pack = &b->packs[p];
	const Size	extra = b->root ? sizeof(DerivedRootV4) : 0;
	GranuleDirPage *page;

	(void) blocks;
	(void) nblocks;
	sift_page_init_part(image, SIFT_PT_DERIVED_LINK, b->gen, 0);
	page = (GranuleDirPage *) SiftPageGetData(image);
	page->magic = DERIVED_DIR_V4_MAGIC;
	page->level = 0;
	page->n = (uint16) pack->n;
	page->ordinal = b->root ? 1 : b->first_gen[p];
	if (b->root)
	{
		DerivedRootV4 v4root;

		page->root = b->ledger->header;
		sift_derived_v4_encode_root(b->ledger, &b->validated, b->epoch_digest,
									b->epoch_levels, b->epoch_pages, &v4root);
		memcpy(page->entries, &v4root, sizeof(v4root));
	}
	const Size	leaf_bytes = v4_leaf_pack_emit(pack, page->entries + extra);
	const Size	stamps = b->root ? sift_derived_inline_epochs(&b->validated) : 0;

	if (stamps > 0)
		memcpy(page->entries + extra + leaf_bytes, b->ledger->epochs, stamps);
	SiftPageSetUsed(image, DIR_HEADER + extra + leaf_bytes + stamps);
	sift_page_seal(image);
}

static BlockNumber
v4_write_stream_bsort(Relation index, const SiftDerivedLedger *ledger, uint64 gen,
					  SiftUncommittedGuard *guard, BlockNumber **blocks, int *nblocks)
{
	int			leaf_cap = Max(8, (ledger->n + 15) / 16);
	/* check-memory: allow one block and separator per V4 leaf page */
	BlockNumber *leaf_blks = palloc_array(BlockNumber, leaf_cap);
	DerivedBranchEntry *leaf_seps = palloc_array(DerivedBranchEntry, leaf_cap);
	V4LeafPack *batch = palloc_array(V4LeafPack, MAX_GENERIC_XLOG_PAGES);
	BlockNumber pending[MAX_GENERIC_XLOG_PAGES];
	uint32		first_gen[MAX_GENERIC_XLOG_PAGES];
	int			nwrites = 0;
	int			nleaves = 0;
	SiftDerivedRecord carry = {0};
	bool		have_carry = false;
	int			read_n = 0;
	SiftDerivedWatermark validated = ledger->validated;
	const uint64 epoch_digest = sift_derived_epoch_digest(ledger->epochs, validated.count);

	validated.head = InvalidBlockNumber;

	while (read_n < ledger->n || have_carry)
	{
		V4LeafPack *pack = &batch[nwrites];
		SiftDerivedRecord last = {0};
		const Size	leaf_lim = (nleaves == 0 && nwrites == 0) ? V4_ROOT_LEAF_PAYLOAD : V4_LEAF_PAYLOAD;

		v4_leaf_pack_reset(pack);
		while (read_n < ledger->n || have_carry)
		{
			SiftDerivedRecord rec;

			if (have_carry)
			{
				rec = carry;
				have_carry = false;
			}
			else
			{
				const uint8 *raw;
				uint32		len;
				const bool	found = sift_bsort_next_raw(ledger->output->sort, &raw, &len);

				SIFT_INVARIANT(found && len == sizeof(SiftDerivedRecord),
							   "read a sorted granule directory record");
				memcpy(&rec, raw, len);
				read_n++;
			}
			if (!v4_leaf_pack_try_add(pack, &rec, leaf_lim))
			{
				carry = rec;
				have_carry = true;
				break;
			}
			if (pack->n == 1)
				first_gen[nwrites] = (uint32) rec.link.src_gen;
			last = rec;
		}
		if (nleaves == 0 && nwrites == 0 && !have_carry && read_n == ledger->n)
		{
			const Size	used = DIR_HEADER + sizeof(DerivedRootV4) + sizeof(DerivedV4LeafHeader) +
				v4_leaf_pack_disk_bytes(pack);
			const int	max_ep = sift_derived_epoch_tree_max_pages(validated.count);
			BlockNumber *pages = palloc_array(BlockNumber, 1 + max_ep);
			uint16		ep_levels = 0;
			uint32		ep_pages = 0;

			if (validated.count > 0 && used + sift_derived_inline_epochs(&validated) > SIFT_PAGE_PAYLOAD)
				validated.head = sift_derived_write_epoch_tree(index, ledger, NULL, gen, guard,
															   pages + 1, InvalidBlockNumber,
															   &ep_levels, &ep_pages);
			pages[0] = sift_uncommitted_guard_alloc_meta(guard, index);
			V4LeafBatch lb = {
				.ledger = ledger, .packs = pack, .first_gen = first_gen, .root = true,
				.validated = validated, .epoch_digest = epoch_digest,
				.epoch_levels = ep_levels, .epoch_pages = ep_pages, .gen = gen
			};
			sift_f2_pages_write(index, pages, 1, fill_v4_leaf, &lb);
			pfree(batch);
			pfree(leaf_blks);
			pfree(leaf_seps);
			*blocks = pages;
			*nblocks = 1 + (int) ep_pages;
			return pages[0];
		}

		if (nleaves == leaf_cap)
		{
			leaf_cap *= 2;
			leaf_blks = repalloc_array(leaf_blks, BlockNumber, leaf_cap);
			leaf_seps = repalloc_array(leaf_seps, DerivedBranchEntry, leaf_cap);
		}
		BlockNumber blk = sift_uncommitted_guard_alloc_meta(guard, index);

		pending[nwrites] = blk;
		leaf_blks[nleaves] = blk;
		leaf_seps[nleaves] = (DerivedBranchEntry) {
			.max_src_gen = last.link.src_gen,
			.max_subkey = sift_derived_record_max_subkey(ledger, &last),
			.child_blk = blk,
			.subtree_records = (uint32) pack->n
		};
		nleaves++;
		nwrites++;
		if (nwrites == MAX_GENERIC_XLOG_PAGES)
		{
			V4LeafBatch lb = {.ledger = ledger, .packs = batch, .first_gen = first_gen, .root = false, .gen = gen};

			sift_f2_pages_write(index, pending, nwrites, fill_v4_leaf, &lb);
			nwrites = 0;
		}
	}
	if (nwrites > 0)
	{
		V4LeafBatch lb = {.ledger = ledger, .packs = batch, .first_gen = first_gen, .root = false, .gen = gen};

		sift_f2_pages_write(index, pending, nwrites, fill_v4_leaf, &lb);
	}
	pfree(batch);

	DirShape	shape = v4_shape_of(ledger->n, nleaves, NULL, NULL);
	const int	max_ep = sift_derived_epoch_tree_max_pages(validated.count);
	BlockNumber *pages = palloc_array(BlockNumber, shape.npages + max_ep);
	DerivedBranchEntry *seps = palloc0_array(DerivedBranchEntry, shape.npages);
	uint16		ep_levels = 0;
	uint32		ep_pages = 0;

	memcpy(pages, leaf_blks, (Size) nleaves * sizeof(BlockNumber));
	memcpy(seps, leaf_seps, (Size) nleaves * sizeof(DerivedBranchEntry));
	pfree(leaf_blks);
	pfree(leaf_seps);

	if (validated.count > 0)
		validated.head = sift_derived_write_epoch_tree(index, ledger, NULL, gen, guard,
													   pages + shape.npages, InvalidBlockNumber,
													   &ep_levels, &ep_pages);

	for (int level = 1; level < shape.levels; level++)
	{
		BlockNumber bpend[64];
		int			ordinals[lengthof(bpend)];
		int			bw = 0;
		V4BranchWrite w = {
			.ledger = ledger, .shape = &shape, .seps = seps, .level = level,
			.ordinals = ordinals, .validated = validated, .epoch_digest = epoch_digest,
			.epoch_levels = ep_levels, .epoch_pages = ep_pages, .gen = gen
		};

		for (int at = 0; at < shape.count[level]; at++)
		{
			const int	n = v4_entry_count(&shape, level, at);
			BlockNumber *out = &pages[shape.offset[level] + at];

			*out = bpend[bw] = sift_uncommitted_guard_alloc_meta(guard, index);
			seps[shape.offset[level] + at] = sift_derived_v3_branch_summary(
				seps + shape.offset[level - 1] + at * shape.fan, n, *out);
			ordinals[bw++] = at;
			if (bw == (int) lengthof(bpend))
			{
				sift_f2_pages_write(index, bpend, bw, fill_v4_branch, &w);
				bw = 0;
			}
		}
		if (bw > 0)
			sift_f2_pages_write(index, bpend, bw, fill_v4_branch, &w);
	}
	pfree(seps);
	*blocks = pages;
	*nblocks = shape.npages + (int) ep_pages;
	return pages[shape.npages - 1];
}

BlockNumber
sift_derived_v4_dir_write(Relation index, const SiftDerivedLedger *ledger,
						  const SiftDerivedLedger *previous, uint64 gen,
						  SiftUncommittedGuard *guard, BlockNumber **blocks, int *nblocks,
						  BlockNumber below)
{
	if (ledger->output != NULL && ledger->output->records == NULL && ledger->n > 0)
		return v4_write_stream_bsort(index, ledger, gen, guard, blocks, nblocks);

	const DirShape old = previous != NULL && previous->v4 ?
		v4_shape_of(previous->n, previous->nleaves, previous->leaf_end, NULL) : (DirShape) {0};
	const bool	validate = below == InvalidBlockNumber && old.levels > 0 && old.v4 &&
		ledger->input != NULL && ledger->input == previous->input;
	V4LeafPack *pack = palloc_object(V4LeafPack);
	DirShape	shape = validate ? old : v4_layout(ledger, previous, &old, pack);
	const int	max_ep = sift_derived_epoch_tree_max_pages(ledger->validated.count);
	/* check-memory: allow one block reference per V4 directory + EpochTree page */
	BlockNumber *pages = palloc_array(BlockNumber, shape.npages + max_ep);
	DerivedBranchEntry *seps = palloc0_array(DerivedBranchEntry, shape.npages);
	SiftDerivedWatermark validated = ledger->validated;
	const uint64 epoch_digest = sift_derived_epoch_digest(ledger->epochs, validated.count);
	uint16		ep_levels = 0;
	uint32		ep_pages = 0;

	validated.head = InvalidBlockNumber;
	if (ledger->output != NULL && ledger->output->records != NULL)
		sift_spool_rewind(ledger->output->records);

	if (shape.levels == 1)
	{
		v4_leaf_pack_reset(pack);
		for (int i = 0; i < ledger->n; i++)
		{
			SiftDerivedRecord item;

			sift_derived_get(ledger, i, &item);
			SIFT_INVARIANT(v4_leaf_pack_try_add(pack, &item, V4_ROOT_LEAF_PAYLOAD),
						   "single-page V4 root leaf must fit");
		}
		const Size	used = DIR_HEADER + sizeof(DerivedRootV4) + sizeof(DerivedV4LeafHeader) +
			v4_leaf_pack_disk_bytes(pack);

		if (validated.count > 0 && used + sift_derived_inline_epochs(&validated) > SIFT_PAGE_PAYLOAD)
			validated.head = sift_derived_write_epoch_tree(index, ledger, previous, gen, guard,
														   pages + 1, below, &ep_levels, &ep_pages);
		pages[0] = sift_uncommitted_guard_alloc_meta(guard, index);
		uint32		fg = 0;
		V4LeafBatch lb = {
			.ledger = ledger, .packs = pack, .first_gen = &fg, .root = true,
			.validated = validated, .epoch_digest = epoch_digest,
			.epoch_levels = ep_levels, .epoch_pages = ep_pages, .gen = gen
		};

		sift_f2_pages_write(index, pages, 1, fill_v4_leaf, &lb);
		pfree(pack);
		pfree(seps);
		if (!validate)
		{
			if (shape.end != NULL)
				pfree(shape.end);
			if (shape.prior != NULL)
				pfree(shape.prior);
		}
		*blocks = pages;
		*nblocks = 1 + (int) ep_pages;
		return pages[0];
	}

	if (validated.count > 0)
		validated.head = sift_derived_write_epoch_tree(index, ledger, previous, gen, guard,
													   pages + shape.npages, below,
													   &ep_levels, &ep_pages);

	if (validate)
	{
		memcpy(pages, previous->blocks, (Size) (shape.npages - 1) * sizeof(*pages));
		sift_derived_v4_read_root_branches(index, previous->root_blk, 0,
										   seps + shape.offset[shape.levels - 2],
										   v4_entry_count(&shape, shape.levels - 1, 0));
	}
	else
	{
		V4LeafPack *batch = palloc_array(V4LeafPack, MAX_GENERIC_XLOG_PAGES);
		BlockNumber pending[MAX_GENERIC_XLOG_PAGES];
		uint32		first_gen[MAX_GENERIC_XLOG_PAGES];
		int			nwrites = 0;
		SiftDerivedRecord *cur_buf = palloc_array(SiftDerivedRecord, V4_LEAF_LZ4_CAP);
		SiftDerivedRecord *old_buf = previous != NULL ? palloc_array(SiftDerivedRecord, V4_LEAF_LZ4_CAP) : NULL;

		for (int at = 0; at < shape.count[0]; at++)
		{
			const int	start = v4_leaf_start(&shape, at);
			const int	n = v4_entry_count(&shape, 0, at);
			const int	was = shape.prior != NULL ? shape.prior[at] : at;
			BlockNumber *out = &pages[shape.offset[0] + at];

			for (int i = 0; i < n; i++)
				sift_derived_get(ledger, start + i, &cur_buf[i]);

			if (previous != NULL && old.v4 && old.levels > 1 &&
				was >= 0 && was < old.count[0] && n == v4_entry_count(&old, 0, was))
			{
				const BlockNumber ob = previous->blocks[old.offset[0] + was];

				if (below == InvalidBlockNumber || ob < below)
				{
					const int	old_start = v4_leaf_start(&old, was);

					for (int i = 0; i < n; i++)
						sift_derived_get(previous, old_start + i, &old_buf[i]);
					if (memcmp(cur_buf, old_buf, (Size) n * sizeof(SiftDerivedRecord)) == 0)
					{
#ifdef SIFT_TESTING
						sift_link_reused++;
#endif
						*out = ob;
						seps[shape.offset[0] + at] = (DerivedBranchEntry) {
							.max_src_gen = cur_buf[n - 1].link.src_gen,
							.max_subkey = sift_derived_record_max_subkey(ledger, &cur_buf[n - 1]),
							.child_blk = ob,
							.subtree_records = (uint32) n
						};
						continue;
					}
				}
			}

			V4LeafPack *dst = &batch[nwrites];

			v4_leaf_pack_reset(dst);
			for (int i = 0; i < n; i++)
				SIFT_INVARIANT(v4_leaf_pack_try_add(dst, &cur_buf[i], V4_LEAF_PAYLOAD),
							   "planned V4 leaf must fit its records");
			first_gen[nwrites] = (uint32) cur_buf[0].link.src_gen;
			*out = pending[nwrites] = sift_uncommitted_guard_alloc_meta(guard, index);
			seps[shape.offset[0] + at] = (DerivedBranchEntry) {
				.max_src_gen = cur_buf[n - 1].link.src_gen,
				.max_subkey = sift_derived_record_max_subkey(ledger, &cur_buf[n - 1]),
				.child_blk = *out,
				.subtree_records = (uint32) n
			};
			nwrites++;
			if (nwrites == MAX_GENERIC_XLOG_PAGES)
			{
				V4LeafBatch lb = {.ledger = ledger, .packs = batch, .first_gen = first_gen, .root = false, .gen = gen};

				sift_f2_pages_write(index, pending, nwrites, fill_v4_leaf, &lb);
				nwrites = 0;
			}
		}
		if (nwrites > 0)
		{
			V4LeafBatch lb = {.ledger = ledger, .packs = batch, .first_gen = first_gen, .root = false, .gen = gen};

			sift_f2_pages_write(index, pending, nwrites, fill_v4_leaf, &lb);
		}
		pfree(batch);
		pfree(cur_buf);
		if (old_buf != NULL)
			pfree(old_buf);
	}

	for (int level = validate ? shape.levels - 1 : 1; level < shape.levels; level++)
	{
		BlockNumber bpend[64];
		int			ordinals[lengthof(bpend)];
		int			bw = 0;
		V4BranchWrite w = {
			.ledger = ledger, .shape = &shape, .seps = seps, .level = level,
			.ordinals = ordinals, .validated = validated, .epoch_digest = epoch_digest,
			.epoch_levels = ep_levels, .epoch_pages = ep_pages, .gen = gen
		};

		for (int at = 0; at < shape.count[level]; at++)
		{
			const int	n = v4_entry_count(&shape, level, at);
			BlockNumber *out = &pages[shape.offset[level] + at];

			if (previous != NULL && old.v4 &&
				sift_derived_v3_branch_reusable(&shape, &old, pages, previous->blocks, level, at, n) &&
				(below == InvalidBlockNumber || previous->blocks[old.offset[level] + at] < below))
			{
#ifdef SIFT_TESTING
				sift_link_reused++;
#endif
				*out = previous->blocks[old.offset[level] + at];
				seps[shape.offset[level] + at] = sift_derived_v3_branch_summary(
					seps + shape.offset[level - 1] + at * shape.fan, n, *out);
				continue;
			}
			*out = bpend[bw] = sift_uncommitted_guard_alloc_meta(guard, index);
			seps[shape.offset[level] + at] = sift_derived_v3_branch_summary(
				seps + shape.offset[level - 1] + at * shape.fan, n, *out);
			ordinals[bw++] = at;
			if (bw == (int) lengthof(bpend))
			{
				sift_f2_pages_write(index, bpend, bw, fill_v4_branch, &w);
				bw = 0;
			}
		}
		if (bw > 0)
			sift_f2_pages_write(index, bpend, bw, fill_v4_branch, &w);
	}

	pfree(pack);
	pfree(seps);
	if (!validate)
	{
		if (shape.end != NULL)
			pfree(shape.end);
		if (shape.prior != NULL)
			pfree(shape.prior);
	}
	*blocks = pages;
	*nblocks = shape.npages + (int) ep_pages;
	return pages[shape.npages - 1];
}
