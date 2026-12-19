/*
 * col/f2/cube/object.c - the object of a scope summary as bytes: the canonical dictionary, the member Bloom filter, the writer that lays the sections
 * out and the reader that finds a key in them in place.
 *
 * Layout: the sections in the order level 0, level 1, ring, month map, level 2, key directory, dictionary, header; then the directory of the
 * sections and the trailer. Each section is written front to back and its counts sit in a footer, so a section is appended without a pass back.
 * Every offset inside a section is from the start of that section.
 */
/* check-memory: allow-allocs the arrays follow the keys and level-1 nodes of one summary, which the build holds by design (88 bytes a node, 104 a key) */
#include "core/host.h"
#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/object_stored.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/mpost.h"
#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/cube/wire.h"
uint64
sift_scope_l0_cube_off(const SiftScopeMeta *m, uint32 slice_id, const SiftScopeL0SliceEntry *slice)
{
	if (m->l0_off64)
	{
		const uint64 hi_off = m->slices_off + (uint64) m->hdr.nl0_slices * sizeof(SiftScopeL0SliceEntry);
		uint32		hi = 0;
		sift_scope_bytes_read(&m->l0, hi_off + (uint64) slice_id * sizeof(uint32), sizeof(hi), &hi);
		return ((uint64) hi << 32) | slice->cube_off;
	}
	return (uint64) slice->cube_off;
}
uint64
sift_scope_l1_base(const SiftScopeMeta *m, const SiftScopeL1Node *n)
{
	if ((n->flags & SIFT_L1_REL_OFF) != 0)
	{
		const uint64 hi_off = m->nodes_off + (uint64) m->hdr.nl1_nodes * sizeof(SiftScopeL1Node);
		uint32		hi = 0;
		sift_scope_bytes_read(&m->l1, hi_off + (uint64) n->node_id * sizeof(uint32), sizeof(hi), &hi);
		return ((uint64) hi << 32) | n->ref_off;
	}
	return (uint64) n->ref_off;
}
static bool
section_find(const SiftScopeSection *obj, uint64 len, const SiftScopeSecEntry *dir, uint32 nsec, uint16 tag, SiftScopeSection *s)
{
	for (uint32 i = 0; i < nsec; i++)
		if (dir[i].tag == tag)
		{
			if (dir[i].off > len || dir[i].len > len - dir[i].off)
				return false;
			*s = *obj;
			s->p = obj->p != NULL ? obj->p + dir[i].off : NULL;
			s->off += dir[i].off;
			s->len = dir[i].len;
			return true;
		}
	return false;
}
static bool
footer_read(const SiftScopeSection *s, uint32 *count, uint64 *pool, uint64 rec_size, uint64 *recs_off, bool *has_hi)
{
	uint32		f[2];
	uint64		extra;
	bool		hi;
	if (s->len < 16)
		return false;
	sift_scope_bytes_read(s, s->len - 16, 8, f);
	sift_scope_bytes_read(s, s->len - 8, 8, pool);
	*count = f[0];
	hi = (f[1] & SIFT_SEC_FOOTER_OFF64) != 0;
	extra = hi ? (uint64) f[0] * sizeof(uint32) : 0;
	if ((uint64) f[0] * rec_size + extra + 16 > s->len || *pool > s->len)
		return false;
	*recs_off = s->len - 16 - extra - (uint64) f[0] * rec_size;
	if (has_hi != NULL)
		*has_hi = hi;
	return *recs_off >= *pool;
}
static bool
footer_open(const SiftScopeSection *s, uint32 expect, uint64 rec_size, uint64 *off, bool lazy, bool expect_hi, bool *out_hi)
{
	uint32		cnt;
	uint64		pool;
	uint64		extra;
	if (!lazy)
	{
		bool		hi = false;
		if (!footer_read(s, &cnt, &pool, rec_size, off, &hi) || cnt != expect)
			return false;
		if (out_hi != NULL)
			*out_hi = hi;
		return true;
	}
	extra = expect_hi ? (uint64) expect * sizeof(uint32) : 0;
	if (s->len < 16 || (uint64) expect * rec_size + extra + 16 > s->len)
		return false;
	*off = s->len - 16 - extra - (uint64) expect * rec_size;
	if (out_hi != NULL)
		*out_hi = expect_hi;
	return true;
}
/* A table of the object read in place: where its bytes are in memory and aligned for its entries; NULL makes the accessors copy each entry out (col/f2/cube/access.h) */
static const void *
table_at(const char *p, uint64 off, size_t align)
{
	return p != NULL && ((uintptr_t) (p + off) & (align - 1)) == 0 ? p + off : NULL;
}
static bool filter_valid(const SiftScopeMetaHeader *h)
{
	if (!((h->flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) ? h->reserved[1] <= INT16_MAX : h->reserved[1] == 0))
		return false;
	return (h->flags & SIFT_SMETA_DSETS) ? h->dset_filter_meas_p1 <= SIFT_SCOPE_MEAS_CAP : h->dset_filter_meas_p1 == 0;
}
int
sift_scope_null_filter_leaf(const SiftScopeMeta *m) { return (m->hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) ? (int) m->hdr.reserved[1] : -1; }
bool
sift_scope_serves_null_filter(const SiftScopeMeta *m, int is_null_leaf) { return (m->hdr.flags & SIFT_SMETA_DUAL_EXCL) || !(m->hdr.flags & SIFT_SMETA_NULL_FILTERED) || is_null_leaf == sift_scope_null_filter_leaf(m); }
int
sift_scope_dset_filter_meas(const SiftScopeMeta *m)
{
	return (m->hdr.flags & SIFT_SMETA_DSETS) && m->hdr.dset_filter_meas_p1 > 0 &&
		m->hdr.dset_filter_meas_p1 <= SIFT_SCOPE_MEAS_CAP ? (int) (m->hdr.dset_filter_meas_p1 - 1) : -1;
}
/* The description of the rings of a header: none without SIFT_SMETA_MULTI_TOPK, else 2..SIFT_SCOPE_TOPK_RINGS_CAP rings of leaves that are there */
static bool rings_valid(const SiftScopeMetaHeader *h, uint32 *nrings)
{
	SiftScopeTopKDesc d;
	memcpy(&d, &h->reserved[0], sizeof(d));
	*nrings = 1;
	if (!(h->flags & SIFT_SMETA_MULTI_TOPK))
		return h->reserved[0] == 0;
	if (d.ntopk_rings < 2 || d.ntopk_rings > SIFT_SCOPE_TOPK_RINGS_CAP || h->time_leaf < 0 || d.nulls_last_mask != (1U << d.ntopk_rings) - 1)
		return false;
	for (uint32 i = 0; i < SIFT_SCOPE_TOPK_RINGS_CAP - 1; i++)
		if ((i < (uint32) d.ntopk_rings - 1) != (d.extra_leaf[i] >= 0))
			return false;
	*nrings = d.ntopk_rings;
	return true;
}
/* Unpacks the ring section of an object that stored it LZ4-compressed: topk then reads the raw bytes, as the offsets of the roots count them */
static bool topk_unpack(SiftScopeMeta *m, bool lz4)
{
	uint32		raw_len;
	uint64		clen;
	char	   *raw, *owned;
	bool		ok;
	m->topk_stored = m->topk.len;
	if (!lz4)
		return true;
	if (m->topk.len <= sizeof(raw_len) || !sift_colz_available(SIFT_CC_ALG_LZ4))
		return false;
	sift_scope_bytes_read(&m->topk, 0, sizeof(raw_len), &raw_len);
	clen = m->topk.len - sizeof(raw_len);
	/* LZ4 cannot expand more than 255 to 1, and the writer keeps a block only when it is smaller: anything else is a damaged length, and the buffer is never larger than the bytes can fill */
	if (raw_len <= clen || raw_len / 255 > clen ||
		raw_len > (uint64) m->hdr.nkeys * m->ntopk_rings * SIFT_SCOPE_TOPK_CAP * sizeof(SiftScopeTopKEntryWide))
		return false;
	sift_colz_require(SIFT_CC_ALG_LZ4, "scope topk");
	/* MEM[MEM-SCOPE-08]: LZ4 ring section unpacked whole in lazy rings cx (nkeys*rings*depth*12 B) */
	raw = palloc((Size) raw_len);
	ok = sift_colz_decompress(SIFT_CC_ALG_LZ4, sift_scope_bytes_view(&m->topk, sizeof(raw_len), clen, &owned), clen, raw, raw_len);
	if (owned != NULL)
		pfree(owned);
	if (!ok)
	{
		pfree(raw);
		return false;
	}
	m->topk_raw = raw;
	m->topk.p = raw;
	m->topk.len = raw_len;
	return true;
}

void
sift_scope_meta_close(SiftScopeMeta *m)
{
	if (m->hot_unpin != NULL && m->hot_pin != NULL)
		m->hot_unpin(m->hot_pin);
	if (m->chunk_close != NULL && m->chunk_reader != NULL)
		m->chunk_close(m->chunk_reader);
	if (m->owner != NULL)
		MemoryContextDelete(m->owner);
	else if (m->topk.read == sift_scope_topk_read_blocks)
	{
		if (m->topk_cx != NULL) MemoryContextDelete(m->topk_cx);
		if (m->topk.arg != NULL) pfree(m->topk.arg);
	}
	else if (m->topk_raw != NULL)
		pfree(m->topk_raw);
	m->hot_pin = m->chunk_reader = m->topk.arg = m->topk_raw = NULL;
	m->hot_unpin = m->chunk_close = NULL;
	m->owner = m->topk_cx = NULL;
	m->topk.read = NULL;
}

bool
sift_scope_meta_open(SiftScopeMeta *m, const char *base, uint64 len) { return sift_scope_meta_open_ex(m, base, len, 0); }

bool
sift_scope_meta_ensure_topk(SiftScopeMeta *m)
{
	bool		ok = true;
	if (m->topk_packed)
	{
		if (m->topk.read == sift_scope_topk_read_blocks)
			ok = sift_scope_topk_open_blocks(m, false);
		else
		{
			MemoryContext old = MemoryContextSwitchTo(m->topk_cx);
			ok = topk_unpack(m, true);
			MemoryContextSwitchTo(old);
		}
		m->topk_packed = !ok;
	}
	return ok;
}

bool
sift_scope_meta_open_ex(SiftScopeMeta *m, const char *base, uint64 len, uint32 flags)
{
	return sift_scope_meta_open_range(m, &(SiftScopeSection) {.p = base,.len = len}, flags);
}

static bool
open_opt_sec(const SiftScopeSection *obj, uint64 dir_off, const SiftScopeSecEntry *dir, uint32 nsec,
			 uint16 tag, SiftScopeSection *out, bool lazy, uint64 min_len, bool (*chk) (const SiftScopeSection *))
{
	if (!section_find(obj, dir_off, dir, nsec, tag, out))
		return true;
	return lazy ? out->len >= min_len : chk(out);
}

bool
sift_scope_meta_open_range(SiftScopeMeta *m, const SiftScopeSection *obj, uint32 flags)
{
	SiftScopeTrailer tr;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	uint64		len = obj->len;
	SiftScopeSection hdr, maps, base_bins, lists;
	uint64		off;
	uint32		topk_flags = 0;
	const bool	lazy = obj->p == NULL && (flags & SIFT_SMETA_OPEN_LAZY_TOPK) != 0;
	memset(m, 0, sizeof(*m));
	if (len < sizeof(tr))
		return false;
	sift_scope_bytes_read(obj, len - sizeof(tr), sizeof(tr), &tr);
	if (tr.magic != SIFT_SCOPE_META_MAGIC || tr.nsec > SIFT_SCOPE_SECTIONS_CAP || tr.dir_off > len - sizeof(tr) ||
		len - sizeof(tr) - tr.dir_off != (uint64) tr.nsec * sizeof(*dir))
		return false;
	sift_scope_bytes_read(obj, tr.dir_off, tr.nsec * sizeof(*dir), dir);
	if (!section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_HDR, &hdr) || hdr.len < sizeof(m->hdr))
		return false;
	sift_scope_bytes_read(&hdr, 0, sizeof(m->hdr), &m->hdr);
	const bool	is_v3 = m->hdr.version == SIFT_SCOPE_META_VER_V3 && (m->hdr.flags & SIFT_SMETA_NATIVE_V3) != 0;
	if (m->hdr.magic != SIFT_SCOPE_META_MAGIC || (!is_v3 && m->hdr.version != SIFT_SCOPE_META_VER) ||
		hdr.len != sizeof(m->hdr) + (is_v3 ? 0 : (uint64) m->hdr.nparts * sizeof(SiftScopePartMapEntry)) ||
		((m->hdr.flags & SIFT_SMETA_TOPK_WIDE) != 0) != (m->hdr.total_granules > SIFT_TOPK_COMPACT_GRANS) || (m->hdr.flags & (SIFT_SMETA_VAR_TOPK | SIFT_SMETA_TOPK_DELTA)) != (SIFT_SMETA_VAR_TOPK | SIFT_SMETA_TOPK_DELTA))
		return false;
	if (!rings_valid(&m->hdr, &m->ntopk_rings) || !filter_valid(&m->hdr) || m->hdr.topk > SIFT_SCOPE_TOPK_CAP || m->hdr.reserved_tail != 0)
		return false;
	if ((m->hdr.flags & SIFT_SMETA_MAP_MEAS) &&
		(!section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_MAP_MEAS, &maps) || !sift_scope_map_meas_read(&m->map_meas, &maps)))
		return false;
	if (section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_BASE_BINS, &base_bins))
	{
		if (!sift_scope_base_bins_read(&m->base_bins, &m->map_meas, &base_bins))
			return false;
		m->has_base_bins = true;
	}
	if ((m->hdr.flags & SIFT_SMETA_LIST_MEAS) &&
		(!section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_LIST_MEAS, &lists) || !sift_scope_list_meas_read(m, &lists)))
		return false;
	m->len = len;
	m->partmap = hdr;
	m->partmap.off += sizeof(m->hdr);
	m->partmap.len -= sizeof(m->hdr);
	if (hdr.p != NULL)
		m->partmap.p += sizeof(m->hdr);
	m->parts = table_at(m->partmap.p, 0, _Alignof(SiftScopePartMapEntry));
	if (!section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_L0_SLICE, &m->l0) || !section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_L1, &m->l1) ||
		!section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_TOPK, &m->topk) || !section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_MONTHMAP, &m->monthmap) ||
		!section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_L2, &m->l2) || !section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_KEYDIR, &m->keydir) ||
		!section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_DICT, &m->dict))
		return false;
	if (section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_ENT_ROUTE, &m->ent_route) &&
		(!(m->hdr.flags & SIFT_SMETA_CLUSTERED_PP) ||
		 (lazy ? m->ent_route.len < sizeof(SiftEntRouteHeader) : !sift_ent_route_check(&m->ent_route))))
		return false;
	if (!open_opt_sec(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_MEMBER_KEYS, &m->member_keys, lazy, sizeof(SiftEntRouteHeader), sift_ent_route_check) ||
		!open_opt_sec(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_PAIR_CKPT_V2, &m->pair_ckpt_v2, lazy, sizeof(SiftPairCkptV2Hdr), sift_pck2_check) ||
		!open_opt_sec(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_MEMBER_POSTINGS, &m->member_postings, lazy, sizeof(SiftMemberPostHdr), sift_mpost_check))
		return false;
	(void) section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_DAYBLOCKS, &m->dayblocks);
	(void) section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_L2_YEAR, &m->l2_year);
	(void) section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_EXCL, &m->excl);
	(void) section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_ENTITY_MONTH, &m->entity_month);
	if (is_v3)
	{
		(void) section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_PART_CUBES, &m->part_cubes);
		(void) section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_KEY_PART_ROUTE, &m->key_part_route);
		if (!section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_PART_DIR, &m->part_dir) || !sift_v3_meta_open(m, lazy)) return false;
	}
	else if (section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_PART_OWNER, &m->part_owner) && m->part_owner.len != (uint64) m->hdr.nparts * sizeof(uint64))
		return false;
	else (void) section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_PART_CONTRIB, &m->part_contrib);
	(void) section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_DSET_STREAMS, &m->dset_streams);
	(void) section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_LAZY_GROUPS, &m->lazy_groups);
	(void) section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_ABSORBED, &m->absorbed);
	if (section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_DIMS_META, &m->dims_meta))
	{
		SiftScopeDimsMetaHdr dmh = {0};
		uint64		doff = sizeof(dmh);
		if (m->dims_meta.len < sizeof(dmh))
			return false;
		sift_scope_bytes_read(&m->dims_meta, 0, sizeof(dmh), &dmh);
		if (dmh.ndims > SIFT_SCOPE_DIMS_CAP || dmh.nrollups > SIFT_SCOPE_ROLLUPS_CAP ||
			doff + (uint64) dmh.ndims * sizeof(SiftScopeDimDesc) + (uint64) dmh.nrollups * sizeof(SiftScopeRollupDef) > m->dims_meta.len)
			return false;
		m->ndims_meta = dmh.ndims;
		m->nrollups_meta = (uint8) dmh.nrollups;
		if (m->ndims_meta > 0)
		{
			sift_scope_bytes_read(&m->dims_meta, doff, (uint64) m->ndims_meta * sizeof(SiftScopeDimDesc), m->dim_desc);
			doff += (uint64) m->ndims_meta * sizeof(SiftScopeDimDesc);
		}
		if (m->nrollups_meta > 0)
			sift_scope_bytes_read(&m->dims_meta, doff, (uint64) m->nrollups_meta * sizeof(SiftScopeRollupDef), m->rollup_def);
	}
	{
		const bool	l0_hi = (m->hdr.flags & SIFT_SMETA_L0_OFF64) != 0;
		const bool	l1_hi = (m->hdr.flags & SIFT_SMETA_L1_OFF64) != 0;
		if (!footer_open(&m->l0, m->hdr.nl0_slices, sizeof(SiftScopeL0SliceEntry), &off, lazy, l0_hi, &m->l0_off64))
			return false;
		m->slices_off = off;
		m->slices = table_at(m->l0.p, off, _Alignof(SiftScopeL0SliceEntry));
		if (!footer_open(&m->l1, m->hdr.nl1_nodes, sizeof(SiftScopeL1Node), &off, lazy, l1_hi, &m->l1_off64))
			return false;
		m->nodes_off = off;
		m->nodes = table_at(m->l1.p, off, _Alignof(SiftScopeL1Node));
		/* L2 never writes a hi[] table (high bits live in SiftScopeL2Root.reserved1[1]); always stays O(1) lazy */
		if (!footer_open(&m->l2, m->hdr.nkeys, sizeof(SiftScopeL2Root), &off, lazy, false, NULL))
			return false;
		m->roots_off = off;
		m->roots = table_at(m->l2.p, off, _Alignof(SiftScopeL2Root));
	}
	if (m->keydir.len != (uint64) ((m->hdr.nkeys + SIFT_SCOPE_KEY_BLOCK - 1) / SIFT_SCOPE_KEY_BLOCK) * sizeof(int64))
		return false;
	for (uint32 i = 0; i < tr.nsec; i++)
	{
		if (dir[i].tag == SEC_SCOPE_TOPK)
			topk_flags = dir[i].flags;
		else if (dir[i].flags != 0)
			return false;
	}
	if (topk_flags == SIFT_SEC_TOPK_BLOCKS || topk_flags == SIFT_SEC_TOPK_BLOCKS64)
	{
		m->topk_packed = (flags & SIFT_SMETA_OPEN_LAZY_TOPK) != 0;
		return sift_scope_topk_open_blocks(m, topk_flags == SIFT_SEC_TOPK_BLOCKS64);
	}
	if (topk_flags != 0 && topk_flags != SIFT_SEC_LZ4)
		return false;
	if (topk_flags == SIFT_SEC_LZ4 && (flags & SIFT_SMETA_OPEN_LAZY_TOPK))
	{
		m->topk_stored = m->topk.len;
		m->topk_cx = CurrentMemoryContext;
		m->topk_packed = true;
		return true;
	}
	return topk_unpack(m, topk_flags == SIFT_SEC_LZ4);
}

const SiftScopeL2Root *
sift_scope_l2_find(const SiftScopeMeta *m, int64 scope_key, SiftScopeL2Root *out)
{
	uint32		nf = m->keydir.len / sizeof(int64),
				lo = 0,
				hi = nf,
				f;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		int64		fence;
		sift_scope_bytes_read(&m->keydir, (uint64) mid * sizeof(fence), sizeof(fence), &fence);
		if (fence <= scope_key)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo == 0)
		return NULL;
	f = lo - 1;
	lo = f * SIFT_SCOPE_KEY_BLOCK;
	hi = Min(m->hdr.nkeys, lo + SIFT_SCOPE_KEY_BLOCK);
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		const SiftScopeL2Root *r = sift_scope_root_at(m, mid, out);
		if (r->scope_key == scope_key)
			return r;
		if (r->scope_key < scope_key)
			lo = mid + 1;
		else
			hi = mid;
	}
	return NULL;
}

bool
sift_scope_gidx_part(const SiftScopeMeta *m, uint32 gidx, uint64 *part_gen, uint32 *granule_id)
{
	uint32		lo = 0,
				hi = m->hdr.nparts;
	const SiftScopePartMapEntry *part;
	SiftScopePartMapEntry entry;
	if (sift_scope_is_native_v3(m)) return sift_v3_gidx_part(m, (uint64) gidx, part_gen, granule_id);
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		part = sift_scope_part_at(m, mid, &entry);
		if (part->base_granule_idx + part->ngranules <= gidx)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo == m->hdr.nparts)
		return false;
	part = sift_scope_part_at(m, lo, &entry);
	if (part->base_granule_idx > gidx || part->part_gen == 0)
		return false;
	*part_gen = part->part_gen;
	*granule_id = gidx - part->base_granule_idx;
	return true;
}

uint32
sift_scope_node_refs(const SiftScopeMeta *m, const SiftScopeL1Node *n, SiftScopeGranRef *out)
{
	WireCur		c;
	int64		prev = 0;
	uint64		ref_off = sift_scope_l1_base(m, n);
	char *owned;
	wire_cur(&c, sift_scope_bytes_view(&m->l1, ref_off, n->ref_len, &owned), n->ref_len);
	for (uint32 i = 0; i < n->nrefs; i++)
	{
		uint64		g = wire_get_var(&c);
		uint32		slice = (uint32) wire_get_var(&c) - 1;
		if (i == 0)
			prev = wire_unzig(g);
		else if (pg_add_s64_overflow(prev, wire_unzig(g), &prev))
			c.bad = true;
		if (prev < 0 || prev > PG_UINT32_MAX)
			c.bad = true;
		out[i] = (SiftScopeGranRef) {(uint32) prev, slice};
	}
	if (owned != NULL)
		pfree(owned);
	if (c.bad)
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: a damaged list of the granules of a node"));
	return n->nrefs;
}

uint32
sift_scope_key_refs(const SiftScopeMeta *m, const SiftScopeL2Root *r, SiftScopeGranRef *out)
{
	uint64		n = 0;
	for (uint32 i = 0; i < r->l1_count; i++)
	{
		const SiftScopeL1Node *nd = sift_scope_node_at(m, r->l1_first + i, &(SiftScopeL1Node) {0});
		if (nd->nrefs > MaxAllocSize / sizeof(SiftScopeGranRef) - n)
			SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: the granules of a key pass %zu", MaxAllocSize / sizeof(SiftScopeGranRef)));
		if (out != NULL)
			sift_scope_node_refs(m, nd, out + n);
		n += nd->nrefs;
	}
	return (uint32) n;
}

static const uint32 bloom_salt[8] = {0x47b6137bU, 0x44974d91U, 0x8824ad5bU, 0xa2b7289dU, 0x705495c7U, 0x2df1424bU, 0x9efc4947U, 0x5c6bfb31U};

/* STOR[STOR-SCOPE-09]: member Bloom sized by node member count (32 B blocks; no skew sizing) */
uint32
sift_bloom_blocks(uint32 members)
{
	return Max(1, (members * 10 + 255) / 256);
}

static inline uint64 member_hash(int64 member)
{
	return hash_bytes_uint32_extended((uint32) member, (uint64) (member >> 32));
}

void
sift_bloom_add(char *bits, uint32 nblocks, int64 member)
{
	uint64		h = member_hash(member);
	uint32	   *blk = (uint32 *) (bits + (uint64) ((h >> 32) % nblocks) * 32);
	for (int i = 0; i < 8; i++)
		blk[i] |= 1U << (((uint32) h * bloom_salt[i]) >> 27);
}

static bool sift_bloom_block_has(const char *block, int64 member)
{
	uint64		h = member_hash(member);
	uint32		blk[8];
	memcpy(blk, block, sizeof(blk));
	for (int i = 0; i < 8; i++)
		if (!(blk[i] & (1U << (((uint32) h * bloom_salt[i]) >> 27))))
			return false;
	return true;
}

/* The exact members of a node: ascending int64 */
static bool
sorted_list_has(const SiftScopeSection *s, uint64 off, uint32 n, int64 member)
{
	uint32		lo = 0;
	while (lo < n)
	{
		uint32		mid = lo + (n - lo) / 2;
		int64		v;
		sift_scope_bytes_read(s, off + (uint64) mid * sizeof(v), sizeof(v), &v);
		if (v == member)
			return true;
		if (v < member)
			lo = mid + 1;
		else
			n = mid;
	}
	return false;
}

bool
sift_scope_node_has_member(const SiftScopeMeta *m, const SiftScopeL1Node *n, int64 member)
{
	uint64		boff;
	if (member < n->member_lo || member > n->member_hi)
		return false;
	if (n->bloom_len == 0)
		return true;
	boff = (n->flags & SIFT_L1_REL_OFF) != 0 ? sift_scope_l1_base(m, n) + n->bloom_off : (uint64) n->bloom_off;
	if (n->flags & SIFT_L1_HAS_BLOOM)
	{
		char		bits[32];
		if (n->bloom_len < 32 || n->bloom_len % 32 != 0)
			SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: a member Bloom filter of %u bytes is not whole 32-byte blocks", (uint32) n->bloom_len));
		sift_scope_bytes_read(&m->l1, boff + (uint64) ((member_hash(member) >> 32) % (n->bloom_len / 32)) * sizeof(bits), sizeof(bits), bits);
		return sift_bloom_block_has(bits, member);
	}
	if (n->bloom_len % 8 != 0)
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: a member list of %u bytes is not whole 8-byte entries", (uint32) n->bloom_len));
	return sorted_list_has(&m->l1, boff, n->bloom_len / 8, member);
}

bool
sift_scope_node_hits_any(const SiftScopeMeta *m, const SiftScopeL1Node *n, const int64 *sorted, uint32 nm)
{
	uint32		lo = 0,
				hi = nm;
	if (nm == 0 || sorted[nm - 1] < n->member_lo || sorted[0] > n->member_hi)
		return false;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		if (sorted[mid] < n->member_lo)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (n->bloom_len == 0)
		return lo < nm && sorted[lo] <= n->member_hi;
	for (; lo < nm && sorted[lo] <= n->member_hi; lo++)
		if (sift_scope_node_has_member(m, n, sorted[lo]))
			return true;
	return false;
}

/* The cell of month in a directory of nmonths cells at off in s */
static bool
month_cell(const SiftScopeSection *s, uint64 off, uint32 nmonths, int32 month, SiftScopeMonthCell *cell)
{
	uint32		lo = 0,
				hi = nmonths;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		sift_scope_bytes_read(s, off + (uint64) mid * sizeof(*cell), sizeof(*cell), cell);
		if (cell->month_id == month)
			return true;
		if (cell->month_id < month)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

static inline SiftScopeNeedMask legacy_need(bool distinct, bool dim_bins) {
	return (SiftScopeNeedMask) {.meas_mask = UINT32_MAX, .dim_mask = UINT32_MAX, .map_mask = UINT32_MAX,
		.rollup_mask = UINT16_MAX, .dset_mask = distinct ? UINT8_MAX : 0, .distinct = distinct, .dim_bins = dim_bins};
}
bool
sift_scope_key_cube_mask_stored(const SiftScopeMeta *m, const SiftScopeL2Root *r, int32 month, SiftScopeNeedMask need, SiftScopeCubeAcc *out)
{
	const SiftScopeSection *s = &m->l2;
	const uint64 base = (r->flags & SIFT_L2_REL_OFF) != 0 ? sift_scope_l2_base(r) : 0;
	const uint64 cbase = (r->flags & (SIFT_L2_REL_OFF | SIFT_L2_CELL_REL)) != 0 ? sift_scope_l2_base(r) : 0;
	SiftScopeMonthCell c;
	if ((r->flags & SIFT_L2_PART_LOCAL) != 0) return sift_v3_key_cube_needs(m, sift_scope_root_ordinal(m, r), month, need.distinct, need.dim_bins, out);
	if (month == SIFT_SCOPE_NO_MONTH)
		return sift_scube_read_ext(m, s, (r->flags & SIFT_L2_REL_OFF) != 0 ? base : (uint64) r->all_cube_off, r->all_cube_len, need, out);
	return month_cell(s, base + r->month_dir_off, r->nmonths, month, &c) && sift_scube_read_ext(m, s, cbase + c.cube_off, c.cube_len, need, out);
}
bool sift_scope_key_cube(const SiftScopeMeta *m, const SiftScopeL2Root *r, int32 month, SiftScopeCubeAcc *out) { return sift_scope_key_cube_mask(m, r, month, SIFT_SCOPE_NEED_ALL, out); }

bool
sift_scope_node_cube_needs_stored(const SiftScopeMeta *m, const SiftScopeL1Node *n, int32 month, bool distinct, bool dim_bins, SiftScopeCubeAcc *out)
{
	const uint64 base = (n->flags & SIFT_L1_REL_OFF) != 0 ? sift_scope_l1_base(m, n) : 0;
	const uint64 cbase = (n->flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0 ? sift_scope_l1_base(m, n) : 0;
	SiftScopeMonthCell c;
	if (month == SIFT_SCOPE_NO_MONTH)
		return sift_scube_read_ext(m, &m->l1, base + n->all_cube_off, n->all_cube_len, legacy_need(distinct, dim_bins), out);
	if (n->flags & SIFT_L1_MONTHS_FROM_DAYS)
	{
		SiftScopeDayTable days;
		SiftScopeMonthTable months;
		char	   *owned = NULL;
		const char *dbytes;
		bool		found = false;
		if (n->day_len == 0 || !sift_scope_bytes_fit(&m->l1, base + n->day_off, n->day_len))
			return false;
		sift_sday_init(&days);
		dbytes = sift_scope_bytes_view(&m->l1, base + n->day_off, n->day_len, &owned);
		if (!sift_l1_days_read(dbytes, n->day_len, &days))
		{
			if (owned != NULL)
				pfree(owned);
			sift_sday_free(&days);
			return false;
		}
		if (owned != NULL)
			pfree(owned);
		sift_smonth_init(&months);
		sift_smonth_from_days(&months, days.shape, &days);
		sift_sday_free(&days);
		for (uint32 i = 0; i < months.n; i++)
			if (months.e[i].month_id == month)
			{
				*out = months.e[i].cube;
				memset(&months.e[i].cube, 0, sizeof(months.e[i].cube));
				found = true;
				break;
			}
		sift_smonth_free(&months);
		return found;
	}
	return month_cell(&m->l1, base + n->month_dir_off, n->nmonths, month, &c) && sift_scube_read_ext(m, &m->l1, cbase + c.cube_off, c.cube_len, legacy_need(distinct, dim_bins), out);
}

bool sift_scope_node_cube(const SiftScopeMeta *m, const SiftScopeL1Node *n, int32 month, SiftScopeCubeAcc *out) { return sift_scope_node_cube_needs(m, n, month, true, true, out); }

bool
sift_scope_slice_cube_needs_stored(const SiftScopeMeta *m, uint32 slice_id, bool distinct, bool dim_bins, SiftScopeCubeAcc *out)
{
	const SiftScopeL0SliceEntry *slice;
	if (slice_id >= m->hdr.nl0_slices)
		return false;
	slice = sift_scope_slice_at(m, slice_id, &(SiftScopeL0SliceEntry) {0});
	return sift_scube_read_needs(&m->l0, sift_scope_l0_cube_off(m, slice_id, slice), slice->cube_len, distinct, dim_bins, out);
}

bool sift_scope_slice_cube(const SiftScopeMeta *m, uint32 slice_id, SiftScopeCubeAcc *out) { return sift_scope_slice_cube_needs(m, slice_id, true, true, out); }

uint32
sift_scope_root_ordinal(const SiftScopeMeta *m, const SiftScopeL2Root *r)
{
	uint32		nf = m->keydir.len / sizeof(int64),
				lo = 0,
				hi = nf,
				f;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		int64		fence;
		sift_scope_bytes_read(&m->keydir, (uint64) mid * sizeof(fence), sizeof(fence), &fence);
		if (fence <= r->scope_key)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo == 0)
		return UINT32_MAX;
	f = lo - 1;
	lo = f * SIFT_SCOPE_KEY_BLOCK;
	hi = Min(m->hdr.nkeys, lo + SIFT_SCOPE_KEY_BLOCK);
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		SiftScopeL2Root scratch;
		const SiftScopeL2Root *at = sift_scope_root_at(m, mid, &scratch);
		if (at->scope_key == r->scope_key)
			return mid;
		if (at->scope_key < r->scope_key)
			lo = mid + 1;
		else
			hi = mid;
	}
	return UINT32_MAX;
}

bool
sift_scope_key_year_cube_mask_stored(const SiftScopeMeta *m, uint32 key_ord, int32 year, SiftScopeNeedMask need, SiftScopeCubeAcc *out)
{
	uint32		cnt,
				lo = 0,
				hi;
	uint64		pool,
				off;
	if (sift_v3_key_is_part_local(m, key_ord)) return sift_v3_key_year_cube(m, key_ord, year, need.distinct, out);
	if (m->l2.len > 0)
	{
		SiftScopeL2Root scratch;
		const SiftScopeL2Root *r = sift_scope_root_at(m, key_ord, &scratch);
		if (r->nmonths == 1)
		{
			SiftScopeMonthCell cell;
			sift_scope_bytes_read(&m->l2, sift_scope_l2_month_dir_off(r), sizeof(cell), &cell);
			return sift_scope_year_of(cell.month_id) == year && sift_scope_key_cube_mask(m, r, cell.month_id, need, out);
		}
	}
	if (m->l2_year.len == 0 || !footer_read(&m->l2_year, &cnt, &pool, sizeof(SiftScopeYearCell), &off, NULL) || cnt == 0)
		return false;
	hi = cnt;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		SiftScopeYearCell cell;
		sift_scope_bytes_read(&m->l2_year, off + (uint64) mid * sizeof(cell), sizeof(cell), &cell);
		if (cell.key_ord == key_ord && cell.year == year)
			return sift_scube_read_ext(m, &m->l2_year, cell.cube_off, cell.cube_len, need, out);
		if (cell.key_ord < key_ord || (cell.key_ord == key_ord && cell.year < year))
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

bool sift_scope_key_year_cube(const SiftScopeMeta *m, uint32 key_ord, int32 year, bool distinct, SiftScopeCubeAcc *out) { return sift_scope_key_year_cube_mask(m, key_ord, year, legacy_need(distinct, true), out); }

/* The days [lo_day, hi_day] of key_ord, each block decompressed once: merged into out[0], or day d into out[d - lo_day] when per_day; false for a damaged block */
static bool
dayblocks_range_read(const SiftScopeSection *sec, uint64 entries_off, uint32 cnt, uint32 key_ord,
					 int32 lo_day, int32 hi_day, SiftScopeCubeAcc *out, bool *any, bool per_day)
{
	const int32 lo_mo = sift_scope_month_of(sift_scope_day_start(lo_day));
	const int32 hi_mo = sift_scope_month_of(sift_scope_day_start(hi_day));
	uint32		lo = 0,
				hi = cnt;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		SiftScopeDayBlockEntry e;
		sift_scope_bytes_read(sec, entries_off + (uint64) mid * sizeof(e), sizeof(e), &e);
		if (e.key_ord < key_ord || (e.key_ord == key_ord && e.month_id < lo_mo))
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo > 0)
	{
		SiftScopeDayBlockEntry prev;
		sift_scope_bytes_read(sec, entries_off + (uint64) (lo - 1) * sizeof(prev), sizeof(prev), &prev);
		if (prev.key_ord == key_ord && (prev.flags & SIFT_DAYBLOCK_KEY_PACK))
			lo--;
	}
	for (uint32 i = lo; i < cnt; i++)
	{
		SiftScopeDayBlockEntry e;
		int32		mstart_day,
					d0,
					d1;
		uint32		want_mask = 0;
		char	   *owned;
		const char *bytes;
		bool		ok;
		sift_scope_bytes_read(sec, entries_off + (uint64) i * sizeof(e), sizeof(e), &e);
		if (e.key_ord != key_ord || e.month_id > hi_mo)
			break;
		if (e.flags & SIFT_DAYBLOCK_KEY_PACK)
		{
			const int64 last_mo = (int64) e.month_id + (int64) e.day_mask;
			if ((int64) lo_mo > last_mo)
				continue;
			if (!sift_scope_bytes_fit(sec, e.off, e.len))
				return false;
			bytes = sift_scope_bytes_view(sec, e.off, e.len, &owned);
			ok = sift_dayblock_unpack_key_range(bytes, &e, lo_day, hi_day, out, any, per_day);
			if (owned != NULL)
				pfree(owned);
			if (!ok)
				return false;
			continue;
		}
		mstart_day = sift_scope_day_of(sift_scope_month_start(e.month_id));
		d0 = Max(0, lo_day - mstart_day);
		d1 = Min(30, hi_day - mstart_day);
		for (int32 d = d0; d <= d1; d++)
			want_mask |= UINT32_C(1) << d;
		if ((e.day_mask & want_mask) == 0)
			continue;
		if (!sift_scope_bytes_fit(sec, e.off, e.len))
			return false;
		bytes = sift_scope_bytes_view(sec, e.off, e.len, &owned);
		ok = per_day ? sift_dayblock_unpack_days(bytes, &e, want_mask, mstart_day - lo_day, out, any) :
			sift_dayblock_unpack_mask(bytes, &e, want_mask, out, any);
		if (owned != NULL)
			pfree(owned);
		if (!ok)
			return false;
	}
	return true;
}

bool
sift_scope_key_dayrange_cube_stored(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *out)
{
	uint32		cnt;
	uint64		pool,
				off;
	bool		any = false;
	if (sift_v3_key_is_part_local(m, key_ord)) return sift_v3_key_dayrange_cube(m, key_ord, lo_day, hi_day, out);
	if (lo_day > hi_day || m->dayblocks.len == 0 ||
		!footer_read(&m->dayblocks, &cnt, &pool, sizeof(SiftScopeDayBlockEntry), &off, NULL) || cnt == 0)
		return false;
	return dayblocks_range_read(&m->dayblocks, off, cnt, key_ord, lo_day, hi_day, out, &any, false) && any;
}

bool
sift_scope_key_days_cubes_stored(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *day, bool *has)
{
	uint32		cnt;
	uint64		pool,
				off;
	if (sift_v3_key_is_part_local(m, key_ord)) return sift_v3_key_days_cubes(m, key_ord, lo_day, hi_day, day, has);
	if (lo_day > hi_day || m->dayblocks.len == 0)
		return true;
	if (!footer_read(&m->dayblocks, &cnt, &pool, sizeof(SiftScopeDayBlockEntry), &off, NULL))
		return false;
	return cnt == 0 || dayblocks_range_read(&m->dayblocks, off, cnt, key_ord, lo_day, hi_day, day, has, true);
}

static bool
excl_find_key(const SiftScopeMeta *m, uint32 key_ord, SiftScopeExclFooter *ft, SiftScopeExclKey *ek)
{
	uint32		lo = 0,
				hi;
	if (m->excl.len < sizeof(*ft))
		return false;
	sift_scope_bytes_read(&m->excl, m->excl.len - sizeof(*ft), sizeof(*ft), ft);
	if (ft->nkeys == 0 || ft->keys_off > m->excl.len || ft->years_off > m->excl.len ||
		ft->months_off > m->excl.len || ft->dayblocks_off > m->excl.len)
		return false;
	hi = ft->nkeys;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		sift_scope_bytes_read(&m->excl, ft->keys_off + (uint64) mid * sizeof(*ek), sizeof(*ek), ek);
		if (ek->key_ord == key_ord)
			return true;
		if (ek->key_ord < key_ord)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

static bool
excl_find_cell(const SiftScopeMeta *m, uint64 base, uint32 n, Size size, Size key_at, int32 key, void *cell)
{
	uint32		lo = 0,
				hi = n;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		int32		k;
		sift_scope_bytes_read(&m->excl, base + (uint64) mid * size, size, cell);
		memcpy(&k, (char *) cell + key_at, sizeof(k));
		if (k == key)
			return true;
		if (k < key)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

bool
sift_scope_excl_cube_mask_stored(const SiftScopeMeta *m, uint32 key_ord, int32 month, SiftScopeNeedMask need, SiftScopeCubeAcc *out)
{
	SiftScopeExclFooter ft;
	SiftScopeExclKey ek;
	SiftScopeExclMonthCell mc;
	if (sift_v3_key_is_part_local(m, key_ord)) return sift_v3_excl_cube(m, key_ord, month, need.distinct, out);
	if (!excl_find_key(m, key_ord, &ft, &ek))
		return false;
	if (month == SIFT_SCOPE_NO_MONTH)
		return sift_scube_read_ext(m, &m->excl, ek.all_off, ek.all_len, need, out);
	return excl_find_cell(m, ft.months_off + (uint64) ek.month_dir_off * sizeof(mc), ek.nmonths, sizeof(mc),
						  offsetof(SiftScopeExclMonthCell, month_id), month, &mc) &&
		sift_scube_read_ext(m, &m->excl, mc.cube_off, mc.cube_len, need, out);
}

bool sift_scope_excl_cube(const SiftScopeMeta *m, uint32 key_ord, int32 month, bool distinct, SiftScopeCubeAcc *out) { return sift_scope_excl_cube_mask(m, key_ord, month, legacy_need(distinct, true), out); }
bool
sift_scope_excl_year_cube_mask_stored(const SiftScopeMeta *m, uint32 key_ord, int32 year, SiftScopeNeedMask need, SiftScopeCubeAcc *out)
{
	SiftScopeExclFooter ft;
	SiftScopeExclKey ek;
	SiftScopeYearCell yc;
	if (sift_v3_key_is_part_local(m, key_ord)) return sift_v3_excl_year_cube(m, key_ord, year, need.distinct, out);
	return excl_find_key(m, key_ord, &ft, &ek) &&
		excl_find_cell(m, ft.years_off + (uint64) ek.year_dir_off * sizeof(yc), ek.nyears, sizeof(yc),
					   offsetof(SiftScopeYearCell, year), year, &yc) &&
		sift_scube_read_ext(m, &m->excl, yc.cube_off, yc.cube_len, need, out);
}
bool sift_scope_excl_year_cube(const SiftScopeMeta *m, uint32 key_ord, int32 year, bool distinct, SiftScopeCubeAcc *out) { return sift_scope_excl_year_cube_mask(m, key_ord, year, legacy_need(distinct, true), out); }

bool
sift_scope_excl_dayrange_cube_stored(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *out)
{
	SiftScopeExclFooter ft;
	bool		any = false;
	if (sift_v3_key_is_part_local(m, key_ord)) return sift_v3_excl_dayrange_cube(m, key_ord, lo_day, hi_day, out);
	if (lo_day > hi_day || m->excl.len < sizeof(ft)) return false;
	sift_scope_bytes_read(&m->excl, m->excl.len - sizeof(ft), sizeof(ft), &ft);
	if (ft.ndayblocks == 0 || !sift_scope_bytes_fit(&m->excl, ft.dayblocks_off, (uint64) ft.ndayblocks * sizeof(SiftScopeDayBlockEntry))) return false;
	return dayblocks_range_read(&m->excl, ft.dayblocks_off, ft.ndayblocks, key_ord, lo_day, hi_day, out, &any, false) && any;
}

bool
sift_scope_excl_days_cubes_stored(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *day, bool *has)
{
	SiftScopeExclFooter ft;
	if (sift_v3_key_is_part_local(m, key_ord)) return sift_v3_excl_days_cubes(m, key_ord, lo_day, hi_day, day, has);
	if (lo_day > hi_day || m->excl.len == 0)
		return true;
	if (m->excl.len < sizeof(ft))
		return false;
	sift_scope_bytes_read(&m->excl, m->excl.len - sizeof(ft), sizeof(ft), &ft);
	if (ft.ndayblocks == 0)
		return true;
	return sift_scope_bytes_fit(&m->excl, ft.dayblocks_off, (uint64) ft.ndayblocks * sizeof(SiftScopeDayBlockEntry)) &&
		dayblocks_range_read(&m->excl, ft.dayblocks_off, ft.ndayblocks, key_ord, lo_day, hi_day, day, has, true);
}

uint32
sift_scope_excl_months(const SiftScopeMeta *m, uint32 key_ord, int32 **months)
{
	SiftScopeExclFooter ft;
	SiftScopeExclKey ek;
	int32	   *out;
	*months = NULL;
	if (sift_v3_key_is_part_local(m, key_ord)) return sift_v3_excl_months(m, key_ord, months);
	if (!excl_find_key(m, key_ord, &ft, &ek) || ek.nmonths == 0)
		return 0;
	out = palloc(ek.nmonths * sizeof(int32));
	for (uint32 i = 0; i < ek.nmonths; i++)
	{
		SiftScopeExclMonthCell mc;
		sift_scope_bytes_read(&m->excl, ft.months_off + (uint64) (ek.month_dir_off + i) * sizeof(mc), sizeof(mc), &mc);
		out[i] = mc.month_id;
	}
	*months = out;
	return ek.nmonths;
}

uint64
sift_scope_ring_excl_mask_ord(const SiftScopeMeta *m, uint32 ord, uint32 ring)
{
	SiftScopeExclFooter ft;
	SiftScopeExclKey ek;
	if (!(m->hdr.flags & SIFT_SMETA_DUAL_EXCL) || m->excl.len == 0 || ring >= SIFT_SCOPE_TOPK_RINGS_CAP ||
		ord == UINT32_MAX || !excl_find_key(m, ord, &ft, &ek))
		return 0;
	return ek.ring_excl_mask[ring];
}

uint64
sift_scope_ring_excl_mask(const SiftScopeMeta *m, const SiftScopeL2Root *r, uint32 ring)
{
	if (!(m->hdr.flags & SIFT_SMETA_DUAL_EXCL) || m->excl.len == 0 || ring >= SIFT_SCOPE_TOPK_RINGS_CAP)
		return 0;
	return sift_scope_ring_excl_mask_ord(m, sift_scope_root_ordinal(m, r), ring);
}

