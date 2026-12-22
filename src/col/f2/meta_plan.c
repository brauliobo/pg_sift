/*
 * col/f2/meta_plan.c - per-planner Block 0 cache (meta, peek, inline partitions,
 * and optional Format 2.4/2.5 tail synopsis) for sift_col / sift_table / derived indexes.
 */
#include "core/host.h"

#include "access/xact.h"
#include "utils/inval.h"
#include "utils/memutils.h"

#include "col/f2/meta.h"
#include "core/f2/manifest/manifest.h"
#include "core/meta_peek.h"
#include "core/page_io.h"

#define META_PLAN_CACHE_SLOTS 16
#define INLINE_HDR(p) ((const SiftMetaInlineHeader *) (SiftPageGetData(p) + SIFT_COL_META(p)->inline_off))

typedef struct MetaPlanSlot
{
	uint64		gen;
	RelFileLocator locator;
	bool		has_peek;
	SiftMetaPeek peek;
	bool		has_meta;
	SiftColMetaPageData meta;
	bool		has_tail;
	Size		tail_len;
	char		tail[SIFT_PAGE_PAYLOAD];
	bool		has_inline;
	int			n_inline;
	SiftPartitionEntry inline_ents[SIFT_META_INLINE_MAX_PARTS];
} MetaPlanSlot;

static MetaPlanSlot meta_plan_slots[META_PLAN_CACHE_SLOTS];
static int	meta_plan_depth;
static uint64 meta_plan_gen = 1;
static const void *meta_plan_glob;
static uint64 meta_plan_inval;
static CommandId meta_plan_cid;

static inline MetaPlanSlot *
meta_plan_bucket(const RelFileLocator *locator)
{
	uint32		h = (uint32) locator->relNumber ^ ((uint32) locator->dbOid * 2654435761u);

	return &meta_plan_slots[h & (META_PLAN_CACHE_SLOTS - 1)];
}

static inline MetaPlanSlot *
meta_plan_find(const RelFileLocator *locator)
{
	MetaPlanSlot *slot = meta_plan_bucket(locator);

	if (slot->gen == meta_plan_gen && RelFileLocatorEquals(slot->locator, *locator))
		return slot;
	return NULL;
}

static inline MetaPlanSlot *
meta_plan_slot(const RelFileLocator *locator)
{
	MetaPlanSlot *slot = meta_plan_bucket(locator);

	if (slot->gen != meta_plan_gen || !RelFileLocatorEquals(slot->locator, *locator))
		*slot = (MetaPlanSlot) {.gen = meta_plan_gen,.locator = *locator};
	return slot;
}

static void
meta_plan_put(const RelFileLocator *locator, const SiftColMetaPageData *m)
{
	MetaPlanSlot *slot = meta_plan_slot(locator);

	slot->has_meta = true;
	slot->meta = *m;
	slot->has_tail = false;
	slot->tail_len = 0;
	slot->has_inline = false;
	slot->n_inline = 0;
	slot->has_peek = true;
	slot->peek = (SiftMetaPeek) {
		.status = SIFT_FMT_KNOWN,
		.major = m->common.format_major,
		.minor = m->common.format_minor,
		.flags = (m->state_flags & SIFT_F2_META_PREFIX_QUARANTINED) ? SIFT_META_QUARANTINED : 0,
	};
}

void
sift_col_meta_plan_put_page(const RelFileLocator *locator, Page page)
{
	const SiftColMetaPageData *m;
	Size		base_end;
	MetaPlanSlot *slot;

	if (meta_plan_depth <= 0)
		return;
	m = SIFT_COL_META(page);
	base_end = sift_col_meta_base_size(m);
	slot = meta_plan_slot(locator);
	meta_plan_put(locator, m);
	if (m->common.struct_size > base_end)
	{
		const Size	avail = (Size) m->common.struct_size - base_end;

		if (avail <= sizeof(slot->tail))
		{
			memcpy(slot->tail, SiftPageGetData(page) + base_end, avail);
			slot->tail_len = avail;
			slot->has_tail = true;
		}
	}
	else
	{
		slot->tail_len = 0;
		slot->has_tail = true;
	}
	if (m->inline_len != 0)
	{
		const int	ni = INLINE_HDR(page)->n_inline_parts;

		if (ni >= 0 && ni <= SIFT_META_INLINE_MAX_PARTS)
		{
			if (ni > 0)
				memcpy(slot->inline_ents, sift_col_meta_inline(page), (Size) ni * sizeof(SiftPartitionEntry));
			slot->n_inline = ni;
			slot->has_inline = true;
		}
	}
	else
	{
		slot->n_inline = 0;
		slot->has_inline = true;
	}
}

bool
sift_col_meta_plan_get_meta(const RelFileLocator *locator, SiftColMetaPageData *out)
{
	const MetaPlanSlot *slot;

	if (meta_plan_depth <= 0 || sift_struct_read_active())
		return false;
	slot = meta_plan_find(locator);
	if (slot == NULL || !slot->has_meta)
		return false;
	*out = slot->meta;
	return true;
}

bool
sift_col_meta_plan_get_inline(const RelFileLocator *locator, SiftColMetaPageData *meta_out,
							  SiftPartitionEntry **inline_entries, int *n)
{
	const MetaPlanSlot *slot;

	if (meta_plan_depth <= 0 || sift_struct_read_active())
		return false;
	slot = meta_plan_find(locator);
	if (slot == NULL || !slot->has_meta || !slot->has_inline)
		return false;
	if (n != NULL)
		*n = slot->n_inline;
	if (inline_entries != NULL)
	{
		if (slot->n_inline > 0)
		{
			*inline_entries = palloc((Size) slot->n_inline * sizeof(SiftPartitionEntry));
			memcpy(*inline_entries, slot->inline_ents, (Size) slot->n_inline * sizeof(SiftPartitionEntry));
		}
		else
			*inline_entries = NULL;
	}
	*meta_out = slot->meta;
	return true;
}

void
sift_meta_plan_cache_begin_glob(const void *glob)
{
	if (meta_plan_depth == 0)
	{
		const uint64 inval = SharedInvalidMessageCounter;
		const CommandId cid = GetCurrentCommandId(false);

		if (glob == NULL || glob != meta_plan_glob || inval != meta_plan_inval || cid != meta_plan_cid)
		{
			meta_plan_gen++;
			meta_plan_glob = glob;
			meta_plan_inval = inval;
			meta_plan_cid = cid;
		}
	}
	meta_plan_depth++;
}

void
sift_meta_plan_cache_end_glob(bool keep_for_glob)
{
	if (--meta_plan_depth <= 0)
	{
		meta_plan_depth = 0;
		if (!keep_for_glob)
		{
			meta_plan_gen++;
			meta_plan_glob = NULL;
		}
	}
}

void
sift_meta_plan_cache_begin(void)
{
	sift_meta_plan_cache_begin_glob(NULL);
}

void
sift_meta_plan_cache_end(void)
{
	sift_meta_plan_cache_end_glob(false);
}

void
sift_col_meta_plan_cache_invalidate(const RelFileLocator *locator)
{
	if (meta_plan_depth <= 0 && meta_plan_glob == NULL)
		return;
	if (locator == NULL)
	{
		meta_plan_gen++;
		meta_plan_glob = NULL;
		return;
	}
	{
		MetaPlanSlot *slot = meta_plan_find(locator);

		if (slot != NULL)
			slot->gen = 0;
	}
}

bool
sift_col_meta_plan_cache_peek(const RelFileLocator *locator, SiftMetaPeek *out)
{
	MetaPlanSlot *slot;

	if (meta_plan_depth <= 0)
		return false;
	slot = meta_plan_find(locator);
	if (slot == NULL || !slot->has_peek)
		return false;
	*out = slot->peek;
	return true;
}

void
sift_col_meta_plan_cache_put_peek(const RelFileLocator *locator, SiftMetaPeek peek)
{
	MetaPlanSlot *slot;

	if (meta_plan_depth <= 0)
		return;
	slot = meta_plan_slot(locator);
	slot->has_peek = true;
	slot->peek = peek;
}

SiftColMetaPageData
sift_col_meta_read_tail(Relation rel, void *tail_buf, Size tail_cap, Size *tail_len_out)
{
	return sift_col_meta_read_tail_inline(rel, NULL, NULL, tail_buf, tail_cap, tail_len_out);
}

SiftColMetaPageData
sift_col_meta_read_tail_inline(Relation rel, SiftPartitionEntry **inline_entries, int *n,
							   void *tail_buf, Size tail_cap, Size *tail_len_out)
{
	SiftStructRead read;
	SiftColMetaPageData copy;
	Size		tlen = 0;

	if (inline_entries != NULL)
		*inline_entries = NULL;
	if (n != NULL)
		*n = 0;
	if (tail_len_out != NULL)
		*tail_len_out = 0;
	if (meta_plan_depth > 0 && !sift_struct_read_active())
	{
		MetaPlanSlot *slot = meta_plan_find(&rel->rd_locator);

		if (slot != NULL && slot->has_meta && slot->has_tail &&
			(inline_entries == NULL || slot->has_inline) && slot->tail_len <= tail_cap)
		{
			if (tail_buf != NULL && slot->tail_len > 0)
				memcpy(tail_buf, slot->tail, slot->tail_len);
			if (tail_len_out != NULL)
				*tail_len_out = slot->tail_len;
			if (n != NULL)
				*n = slot->n_inline;
			if (inline_entries != NULL && slot->n_inline > 0)
			{
				*inline_entries = palloc((Size) slot->n_inline * sizeof(SiftPartitionEntry));
				memcpy(*inline_entries, slot->inline_ents, (Size) slot->n_inline * sizeof(SiftPartitionEntry));
			}
			return slot->meta;
		}
	}
	sift_struct_read_lock(rel, &read);
	PG_TRY();
	{
		const Page	page = BufferGetPage(read.meta);
		const Size	base_end = sift_col_meta_base_size(SIFT_COL_META(page));

		copy = *SIFT_COL_META(page);
		if (inline_entries != NULL && n != NULL)
			sift_col_meta_copy_inline(page, inline_entries, n);
		if (tail_buf != NULL && copy.common.struct_size > base_end)
		{
			const Size	avail = (Size) copy.common.struct_size - base_end;

			if (avail <= tail_cap)
			{
				memcpy(tail_buf, SiftPageGetData(page) + base_end, avail);
				tlen = avail;
			}
		}
		sift_col_meta_plan_put_page(&rel->rd_locator, page);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	if (tail_len_out != NULL)
		*tail_len_out = tlen;
	return copy;
}

void
sift_col_meta_tail_apply(Page page, uint64 set_flag, uint64 clear_mask,
						 void *wire, Size syn_bytes, Size crc_off, Size crc_from)
{
	SiftColMetaPageData *m = SIFT_COL_META(page);
	const Size	base_end = sift_col_meta_base_size(m);
	const Size	prev_size = m->common.struct_size;

	if (wire != NULL && syn_bytes > 0 && base_end + syn_bytes <= SIFT_PAGE_PAYLOAD)
	{
		if (crc_from > 0 && syn_bytes >= crc_from)
		{
			uint32		crc = sift_crc32c((const char *) wire + crc_from, syn_bytes - crc_from);

			memcpy((char *) wire + crc_off, &crc, sizeof(crc));
		}
		memcpy(SiftPageGetData(page) + base_end, wire, syn_bytes);
		if (prev_size > base_end + syn_bytes)
			memset(SiftPageGetData(page) + base_end + syn_bytes, 0, prev_size - (base_end + syn_bytes));
		m->common.compat_flags &= ~clear_mask;
		m->common.compat_flags |= set_flag;
		if (set_flag == SIFT_F24_PLANNER_COST_SYNOPSIS && m->common.format_minor < SIFT_F2_FMT_2_4)
			m->common.format_minor = SIFT_F2_FMT_2_4;
		sift_meta_seal(page, base_end + syn_bytes);
		return;
	}
	m->common.compat_flags &= ~set_flag;
	if (prev_size > base_end)
		memset(SiftPageGetData(page) + base_end, 0, prev_size - base_end);
	sift_meta_seal(page, base_end);
}

bool
sift_col_meta_tail_check_hdr(const SiftColMetaPageData *meta, uint64 flag,
							 const void *tail, Size tail_len, Size hdr_len, void *hdr_out)
{
	if (meta == NULL || (meta->common.compat_flags & flag) == 0 || tail == NULL || tail_len < hdr_len)
		return false;
	memcpy(hdr_out, tail, hdr_len);
	return true;
}
