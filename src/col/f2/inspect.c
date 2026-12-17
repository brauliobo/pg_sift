/*
 * col/f2/inspect.c - sift_index_size_breakdown(regclass, exact) and sift.col_sections of format major 2: where the bytes of a sift_col index or a sift_table are, by category. Every block of the
 * index is counted once, so the categories add up to pg_relation_size. By default the count reads the metadata alone (the manifest, the section directories and column statistics of the
 * parts, the allocator root): the streams by section and column, the free blocks, the column deltas, and every other page as manifest_meta. exact reads every granule and every block: a
 * page that is not part of a stream (metapage, manifest, allocator, delete vectors, slab) by its type and the exceptions of the chunks apart. sift.col_sections splits the chunks by leaf.
 */
#include "postgres.h"

#include "catalog/pg_type.h"
#include "fmgr.h"
#include "funcapi.h"
#include "utils/builtins.h"
#include "utils/rel.h"
#include "utils/xid8.h"

#include "col/am.h"
#include "col/f2/meta.h"
#include "col/f2/choices.h"
#include "col/f2/f2.h"
#include "col/f2/cache.h"
#include "col/f2/cube/meta.h"
#include "col/f2/marks.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/scope/scope.h"
#include "col/f2/stats.h"
#include "col/granule/int.h"
#include "core/catname.h"
#include "core/derived.h"
#include "core/explain.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/meta.h"
#include "core/horizon.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/sql/api.h"
#include "core/sql/sql.h"

PG_FUNCTION_INFO_V1(sift_index_size_breakdown);
PG_FUNCTION_INFO_V1(sift_shrink_detail);

typedef enum SizeCat
{
	CAT_GRANULE_TID,
	CAT_GRANULE_INT,
	CAT_GRANULE_FLOAT,
	CAT_GRANULE_NUM,
	CAT_GRANULE_STR,
	CAT_GRANULE_UUID,
	CAT_GRANULE_EXC,
	CAT_DICTS,
	CAT_ZONES_TSTRIDE,
	CAT_PREAGG,
	CAT_SCOPE_META,
	CAT_TID_INDEX,
	CAT_DELVEC_PENDDEL,
	CAT_L0_SLAB,
	CAT_COL_DELTA,
	CAT_DIRECTORIES,
	CAT_MANIFEST_META,
	CAT_FSM_FREE,
	CAT_PAGE_SLACK,
	CAT_GRANULE_TSTRIDE,
	CAT_SKIP_INDEX,
	CAT_SCOPE_L0_SLICE,
	CAT_SCOPE_L1,
	CAT_SCOPE_L2,
	CAT_SCOPE_DAYBLOCKS,
	CAT_SCOPE_TOPK,
	CAT_SCOPE_MONTHMAP,
	CAT_SCOPE_ENTITY_MONTH,
	CAT_COUNT
} SizeCat;

static const char *const cat_names[CAT_COUNT] = {
	"granule_tid", "granule_int", "granule_float", "granule_num", "granule_str", "granule_uuid", "granule_exc", "dicts", "zones_tstride", "preagg", "scope_meta", "tid_index",
	"delvec_penddel", "l0_slab", "col_delta", "directories", "manifest_meta", "fsm_free", "page_slack", "tstride", "skip_index", "scope_l0_slice", "scope_l1", "scope_l2",
	"scope_dayblocks", "scope_topk", "scope_monthmap", "scope_entity_month"
};

/* What a census adds to: the categories in bytes, and the chunks of the first nleaf columns of each granule (chunk 0 is the _tid) in leaf (NULL, 0: by category) */
typedef struct Census
{
	uint64		bytes[CAT_COUNT];
	uint64		cols;			/* the column chunks counted so far (granule_bytes_fast) */
	uint64		inline_bytes;	/* sections held inside SIFT_PT_PARTHDR, subtracted from CAT_MANIFEST_META */
	uint64	   *leaf;
	int			nleaf;
	bool		exact;
} Census;

static SizeCat
chunk_cat(uint16 enc)
{
	switch (enc & SIFT_ENC_MASK)
	{
		case SIFT_CENC_TID_DELTA:
		case SIFT_CENC_TID_BLOCK:
			return CAT_GRANULE_TID;
		case SIFT_CENC_FLOAT_RAW:
		case SIFT_CENC_ALP:
		case SIFT_CENC_SCALE:
		case SIFT_CENC_FLOAT_BSS:
		case SIFT_CENC_ALP_RD:
			return CAT_GRANULE_FLOAT;
		case SIFT_CENC_NUM64:
		case SIFT_CENC_NUM128:
			return CAT_GRANULE_NUM;
		case SIFT_CENC_DICT_CODE:
		case SIFT_CENC_STR_INLINE:
		case SIFT_CENC_STR_VIEW:
		case SIFT_CENC_STR_FSST:
		case SIFT_CENC_STR_BLOCK:
		case SIFT_CENC_STR_PROMO:
			return CAT_GRANULE_STR;
		case SIFT_CENC_UUID16:
		case SIFT_CENC_INTERVAL16:
		case SIFT_CENC_FIXED16:
			return CAT_GRANULE_UUID;
		default:
			return CAT_GRANULE_INT;
	}
}

static SizeCat
section_cat(uint16 tag)
{
	switch (tag)
	{
		case SEC_GRANULE_DIR:
		case SEC_TID_INDEX:
		case SEC_TID_OFFSETS:
		case SEC_TID_HASH:
		case SEC_ROW_PACK:
			return CAT_TID_INDEX;
		case SEC_DICTS:
			return CAT_DICTS;
		case SEC_ZONES:
		case SEC_KEY_MARKS:
		case SEC_COL_STATS:
		case SEC_MERGEABLE_STATS:
		case SEC_AGG_TOTALS:
			return CAT_ZONES_TSTRIDE;
		case SEC_GRANULE_TSTRIDE:
			return CAT_GRANULE_TSTRIDE;
		case SEC_SKIP_INDEX:
			return CAT_SKIP_INDEX;
		case SEC_DELVEC:
			return CAT_DELVEC_PENDDEL;
		case SEC_DERIVED_LIST:
		case SEC_LOOKUP_DEPS:
		case SEC_LOOKUP_RAW_CUBE:
		case SEC_LOOKUP_ROUTE:
		case SEC_PREAGG_CONTRIB:
		case SEC_PREAGG:
		case SEC_PREAGG_SUPER:
		case SEC_PREAGG_ROLLUP:
		case SEC_PREAGG_EXCEPT:
		case SEC_PREAGG_FAMILY_META:
		case SEC_PREAGG_COND_STREAMS:
		case SEC_PREAGG_CELL_COUNTS:
		case SEC_SETS:
		case SEC_HLL:
		case SEC_KTAB:
		case SEC_RUNS:
		case SEC_POINT:
		case SEC_KLL:
			return CAT_PREAGG;
		case SEC_SCOPE_L0_SLICE:
			return CAT_SCOPE_L0_SLICE;
		case SEC_SCOPE_L1:
			return CAT_SCOPE_L1;
		case SEC_SCOPE_L2:
		case SEC_SCOPE_L2_YEAR:
			return CAT_SCOPE_L2;
		case SEC_SCOPE_DAYBLOCKS:
			return CAT_SCOPE_DAYBLOCKS;
		case SEC_SCOPE_TOPK:
			return CAT_SCOPE_TOPK;
		case SEC_SCOPE_MONTHMAP:
		case SEC_SCOPE_COW_MM:
			return CAT_SCOPE_MONTHMAP;
		case SEC_SCOPE_ENTITY_MONTH:
		case SEC_SCOPE_COW_EM:
			return CAT_SCOPE_ENTITY_MONTH;
		default:
			return CAT_SCOPE_META;
	}
}

static SizeCat
page_cat(uint16 type)
{
	switch (type)
	{
		case SIFT_PT_SCOPEDIR:
			return CAT_SCOPE_META;
		case SIFT_PT_DELVEC:
		case SIFT_PT_PEND_DEL:
			return CAT_DELVEC_PENDDEL;
		case SIFT_PT_L0_SLAB:
			return CAT_L0_SLAB;
		case SIFT_PT_COL_DELTA:
		case SIFT_PT_COL_DELTA_DIR:
			return CAT_COL_DELTA;
		case SIFT_PT_TIERDIR:
		case SIFT_PT_DERIVED_LINK:
		case SIFT_PT_KEYJRNL:
			return CAT_DIRECTORIES;
		case SIFT_PT_PART_TAIL:
		default:
			return CAT_MANIFEST_META;
	}
}

/* exact: every block of the relation by its page type; the stream pages (SIFT_PT_DATA) are counted, and the free ones */
static uint64
census_pages(Relation rel, BlockNumber nblocks, uint64 *bytes)
{
	uint64		data_pages = 0;

	for (BlockNumber b = 0; b < nblocks; b++)
	{
		Buffer		buf;
		Page		page;

		CHECK_FOR_INTERRUPTS();
		buf = sift_blk_read(rel, b, BUFFER_LOCK_SHARE);
		page = BufferGetPage(buf);
		if (PageIsNew(page) || !sift_page_layout_ok((const char *) page) || SiftPageGetOpaque(page)->type == SIFT_PT_FREE)
			bytes[CAT_FSM_FREE] += BLCKSZ;
		else if (SiftPageGetOpaque(page)->type == SIFT_PT_DATA)
			data_pages++;
		else
		{
			uint32		used = SiftPageGetUsed(page) + SIFT_PAGE_DATA_OFFSET;

			bytes[page_cat(SiftPageGetOpaque(page)->type)] += used;
			bytes[CAT_PAGE_SLACK] += BLCKSZ - used;
		}
		UnlockReleaseBuffer(buf);
	}
	return data_pages;
}

/* exact: the chunks of every granule of a part by encoding, the exception blocks apart; the framing of the granules and what lies between them goes with the _tid */
static uint64
granule_bytes(Relation rel, const SiftPart *part, Census *c)
{
	uint64		covered = 0;

	for (uint32 g = 0; g < part->hdr.ngranules; g++)
	{
		SiftGranuleDesc gd;
		char	   *rec;
		SiftGranuleView v;
		uint64		chunks = 0;

		CHECK_FOR_INTERRUPTS();
		rec = sift_part_read_granule(rel, part, g, &gd);
		v = sift_granule_open_part(rel, part, rec, gd.data_len, &gd);
		for (int i = 0; i < v.hdr->nchunks; i++)
		{
			SiftChunk	ch;
			uint64		exc;

			sift_chunk_open(&v, i, &ch);
			exc = ch.exc_len;
			chunks += ch.ref->len;
			if (i >= 1 && i <= c->nleaf)
			{
				c->leaf[i - 1] += ch.ref->len;
				continue;
			}
			c->bytes[CAT_GRANULE_EXC] += exc;
			c->bytes[chunk_cat(ch.ref->enc)] += ch.ref->len - Min(exc, ch.ref->len);
		}
		c->bytes[CAT_GRANULE_TID] += gd.data_len - Min(chunks, gd.data_len);
		covered += gd.data_len;
	}
	return covered;
}

static void
add_column(Census *c, int col, uint16 enc, uint64 len)
{
	c->cols += len;
	if (col < c->nleaf)
		c->leaf[col] += len;
	else
		c->bytes[chunk_cat(enc)] += len;
}

static void
add_chunk_ref(int col, const SiftChunkRef *ref, void *arg)
{
	add_column(arg, col, ref->enc, ref->len);
}

/* From the metadata: the bytes of each column and its dominant encoding from SEC_COL_STATS, else from the granule headers (exceptions stay with their column); the rest of the section is the _tid */
static uint64
granule_bytes_fast(Relation rel, const SiftPart *part, uint64 sec_len, Census *c)
{
	SiftColStats cs;
	uint64		before = c->cols;

	if (sift_part_col_stats(rel, part, &cs))
		for (int col = 0; col < part->hdr.ncols; col++)
		{
			SiftPartColStat st = sift_col_stats_get(&cs, col);

			add_column(c, col, st.dominant_enc, st.total_bytes);
		}
	else
		sift_f2_part_chunk_refs(rel, part, add_chunk_ref, c);
	c->bytes[CAT_GRANULE_TID] += sec_len - Min(sec_len, c->cols - before);
	return sec_len;
}

/* The packed summary of a scope (one SEC_SCOPE_HDR section): its stored bytes split in the shares its sections take of the raw object, what no level takes as scope_meta */
static void
scope_bytes(Relation rel, const SiftPart *part, uint64 stored, Census *c)
{
	SiftScopeMeta m;
	uint64		split = 0;
	ScopeChunkReader *r;

	if (!sift_f2_scope_open_part(rel, part, &m, SIFT_SMETA_OPEN_LAZY_TOPK))
		SIFT_CORRUPT(rel, "The scope summary is damaged.");
	r = m.chunk_reader;
	if (r->cow == NULL)
	{
		c->bytes[CAT_SCOPE_ENTITY_MONTH] += r->em_len;
		stored -= Min(stored, r->em_len);
	}
	{
		const struct
		{
			SizeCat		cat;
			uint64		len;
		}			levels[] = {
			{CAT_SCOPE_L0_SLICE, m.l0.len}, {CAT_SCOPE_L1, m.l1.len}, {CAT_SCOPE_L2, m.l2.len + m.l2_year.len}, {CAT_SCOPE_DAYBLOCKS, m.dayblocks.len},
			{CAT_SCOPE_TOPK, m.topk_packed ? m.topk_stored : m.topk.len}, {CAT_SCOPE_MONTHMAP, r->cow == NULL ? m.monthmap.len : 0}
		};

		for (int i = 0; i < lengthof(levels) && m.len > 0; i++)
		{
			uint64		share = (uint64) ((double) stored * levels[i].len / m.len);

			c->bytes[levels[i].cat] += share;
			split += share;
		}
	}
	c->bytes[CAT_SCOPE_META] += stored - Min(stored, split);
	sift_scope_meta_close(&m);
}

/* The stream of a part: its sections by category, the rest of its pages as slack */
static uint64
stream_bytes(Relation rel, const SiftPart *part, Census *c)
{
	uint64		pages = SIFT_PAYLOAD_PAGES(part->hdr.stream_bytes);
	uint64		counted = 0;

	for (int i = 0; i < part->hdr.nsec; i++)
	{
		const SiftSecDirEntry *s = &part->secdir[i];
		uint64		got = s->len;

		if (s->tag == SEC_GRANULES)
			got = c->exact ? granule_bytes(rel, part, c) : granule_bytes_fast(rel, part, s->len, c);
		else if (s->tag == SEC_SCOPE_HDR || s->tag == SEC_SCOPE_ROOT)
		{
			uint64		inline_chunks = 0;

			if (s->tag == SEC_SCOPE_ROOT)
			{
				ScopeChunkExtent *exts;
				uint32		n;

				(void) sift_scope_root_read(rel, part, s, &exts, &n);
				for (uint32 j = 0; j < n; j++)
					if (exts[j].extent_count > 0)
					{
						got += exts[j].len;
						pages += SIFT_PAYLOAD_PAGES(exts[j].len);
					}
					else
						inline_chunks += exts[j].len;
				pfree(exts);
			}
			scope_bytes(rel, part, got + inline_chunks, c);
			c->inline_bytes += inline_chunks;
		}
		else
			c->bytes[section_cat(s->tag)] += s->len;
		if (s->flags & SIFT_SEC_FLAG_INLINE)
			c->inline_bytes += got;
		else
			counted += got;
	}
	if (pages == 0)
		c->inline_bytes += counted;
	else
		c->bytes[CAT_PAGE_SLACK] += pages * BLCKSZ - Min(pages * BLCKSZ, counted);
	return pages;
}

/* The live parts and the held scopes, each opened in a context of its own: the pages of their streams */
static uint64
census_streams(Relation rel, const SiftColMetaPageData *meta, const SiftManifestRead *all, Census *c)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift size census part");
	MemoryContext old = MemoryContextSwitchTo(cx);
	uint64		live_pages = 0;
	int			nscopes;
	SiftManifestScopeRef *scopes;

	for (int i = 0; i < all->n; i++)
	{
		int			n;
		SiftPartDesc *parts = sift_manifest_read_parts(rel, &all->entries[i], &n);

		for (int j = 0; j < n; j++)
		{
			CHECK_FOR_INTERRUPTS();
			if (!(parts[j].ext_flags & SIFT_PART_EXT_REMOTE))
				live_pages += stream_bytes(rel, sift_part_open_desc(rel, &parts[j], (uint32) all->entries[i].part_id), c);
		}
		MemoryContextReset(cx);
	}
	scopes = sift_manifest_read_scopes(rel, meta, &nscopes);
	for (int i = 0; i < nscopes; i++)
		if ((scopes[i].flags & SIFT_SCOPEREF_HELD) && scopes[i].header_blk != InvalidBlockNumber)
			live_pages += stream_bytes(rel, sift_part_open(rel, scopes[i].header_blk, scopes[i].meta_gen, 0), c);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return live_pages;
}

/*
 * From the metadata: the free blocks the allocator root counts that are in the file (the span between the end of the file and the high-water mark is never written, so it is free) and those
 * past the high-water mark, the pages of the column delta chains; every other page is manifest_meta
 */
static void
census_pages_fast(Relation rel, const SiftColMetaPageData *meta, const SiftManifestRead *all, uint64 live_pages, BlockNumber nblocks, Census *c)
{
	SiftFsmStats st = sift_fsm_stats_fast(rel);
	int64		free_blocks = (int64) (st.quarantine_blocks + st.struct_pending_blocks) + (int64) nblocks - (int64) meta->high_water;
	uint64		delta_pages = 0;
	uint64		used;

	for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
		free_blocks += (int64) st.class_blocks[k];
	free_blocks = Max(free_blocks, 0);
	for (int i = 0; i < all->n; i++)
		if (all->entries[i].flags & SIFT_PARTENTRY_HAS_COL_DELTA)
			delta_pages += sift_manifest_read_col_delta(rel, &all->entries[i]).npages;
	used = live_pages + (uint64) free_blocks + delta_pages;
	c->bytes[CAT_FSM_FREE] += (uint64) free_blocks * BLCKSZ;
	c->bytes[CAT_COL_DELTA] += delta_pages * BLCKSZ;
	c->bytes[CAT_MANIFEST_META] += nblocks > used ? (nblocks - used) * BLCKSZ : 0;
}

typedef struct DerivedCensus
{
	Census	   *c;
	uint64		pages;
} DerivedCensus;

static void
census_derived_part(Relation rel, uint64 part_id, const SiftPartDesc *part, void *arg)
{
	DerivedCensus *d = arg;

	d->pages += stream_bytes(rel, sift_part_open_desc(rel, part, (uint32) part_id), d->c);
}

/* Every block of the relation once: O(parts + scopes) from the metadata, or (exact) every granule and every block read */
static uint64
size_census(const SiftApiRel *r, Census *c, uint64 *rows)
{
	Relation	rel = r->rel;
	bool		derived = sift_api_am_is_derived(r->am);
	bool		guarded;
	SiftColMetaPageData meta;
	SiftManifestRead all = {0};
	uint64		live_pages;
	BlockNumber nblocks;

	*rows = 0;
	if (r->peek.status == SIFT_FMT_EMPTY)
		return 0;
	guarded = derived && sift_horizon_read_guard(rel);
	meta = sift_col_meta_read(rel);
	*rows = meta.total_rows;
	if (derived)
	{
		DerivedCensus d = {.c = c};

		sift_derived_inspect_parts(rel, &meta, census_derived_part, &d);
		live_pages = d.pages;
	}
	else
	{
		all = sift_manifest_read_range(rel, NULL, NULL);
		live_pages = census_streams(rel, &meta, &all, c);
	}
	nblocks = RelationGetNumberOfBlocks(rel);
	if (c->exact)
	{
		uint64		data_pages = census_pages(rel, nblocks, c->bytes);

		c->bytes[CAT_FSM_FREE] += (data_pages - Min(data_pages, live_pages)) * BLCKSZ;
	}
	else
		census_pages_fast(rel, &meta, &all, live_pages, nblocks, c);
	sift_horizon_read_unguard(rel, guarded);
	c->bytes[CAT_MANIFEST_META] -= Min(c->bytes[CAT_MANIFEST_META], c->inline_bytes);
	if (all.entries != NULL)
		pfree(all.entries);
	return (uint64) nblocks * BLCKSZ;
}

static const Oid breakdown_types[] = {TEXTOID, INT8OID, NUMERICOID, NUMERICOID};
static const Oid section_types[] = {TEXTOID, TEXTOID, INT8OID};

static Relation
open_inspected(Oid relid, SiftApiRel *r)
{
	*r = sift_api_open(relid, AccessShareLock);
	if (r->peek.major != SIFT_FORMAT2_MAJOR && !(sift_api_am_is_derived(r->am) && r->peek.status == SIFT_FMT_EMPTY))
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("index \"%s\" is not a sift index of format major 2", RelationGetRelationName(r->rel))));
	return r->rel;
}

Datum
sift_index_size_breakdown(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	SiftApiRel	r;
	Census		c = {.exact = PG_NARGS() > 1 && PG_GETARG_BOOL(1)};
	uint64		rows;
	uint64		total;
	Datum		values[4];
	bool		nulls[4] = {false};

	open_inspected(PG_GETARG_OID(0), &r);
	total = size_census(&r, &c, &rows);
	InitMaterializedSRF(fcinfo, 0);
	sift_api_check_desc(rsi->setDesc, breakdown_types, lengthof(breakdown_types), lengthof(breakdown_types));
	for (int k = 0; k < CAT_COUNT; k++)
	{
		values[0] = CStringGetTextDatum(cat_names[k]);
		values[1] = Int64GetDatum((int64) c.bytes[k]);
		values[2] = DirectFunctionCall1(float8_numeric, Float8GetDatum(total ? rint(c.bytes[k] * 10000.0 / total) / 100 : 0));
		values[3] = DirectFunctionCall1(float8_numeric, Float8GetDatum(rows ? rint((double) c.bytes[k] * 100 / rows) / 100 : 0));
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, values, nulls);
	}
	sift_api_close(&r, AccessShareLock);
	return (Datum) 0;
}

static void
put_section(ReturnSetInfo *rsi, const char *section, const char *leaf, uint64 bytes)
{
	Datum		v[3] = {CStringGetTextDatum(section), leaf != NULL ? CStringGetTextDatum(leaf) : (Datum) 0, Int64GetDatum((int64) bytes)};
	bool		nulls[3] = {false, leaf == NULL, false};

	tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
}

/*
 * sift.col_sections(rel[, exact]): the categories of the breakdown as sections, the chunks of a sift_col index by leaf; the rows add up to the size of the relation. The parts of a sift_table hold
 * the columns of the schema they were written under, so its chunks stay by category
 */
Datum
sift_f2_sections(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	SiftApiRel	r;
	Relation	rel = open_inspected(PG_GETARG_OID(0), &r);
	const SiftColSchema *schema = r.am == SIFT_API_COL ? sift_col_rel(rel)->schema : NULL;
	Census		c = {.nleaf = schema != NULL ? schema->ncols : 0, .exact = PG_NARGS() > 1 && PG_GETARG_BOOL(1)};
	uint64		rows;

	c.leaf = palloc0(Max(c.nleaf, 1) * sizeof(uint64));
	size_census(&r, &c, &rows);
	InitMaterializedSRF(fcinfo, 0);
	sift_api_check_desc(rsi->setDesc, section_types, lengthof(section_types), lengthof(section_types));
	for (int i = 0; i < c.nleaf; i++)
		put_section(rsi, "chunks", schema->cols[i].path != NULL && schema->cols[i].path[0] != '\0' ? schema->cols[i].path : NameStr(TupleDescAttr(rel->rd_att, schema->cols[i].attno - 1)->attname), c.leaf[i]);
	for (int k = 0; k < CAT_COUNT; k++)
		put_section(rsi, cat_names[k], NULL, c.bytes[k]);
	sift_api_close(&r, AccessShareLock);
	return (Datum) 0;
}

/* Structured reclamation blocker: distinguishes feedback_xmin, safety_window, snapshot, structural_reader, and replay_floor. */
static const char *
reclaim_blocker(Relation rel, const SiftFsmQuarantinePeek *p)
{
	bool		held = p->blocks > 0 && FullTransactionIdIsValid(p->min_safexid);
	FullTransactionId lag;

	if ((p->blocks > 0 && p->vacuum_reading) || p->struct_reader_blocked)
		return "structural_reader";
	if (held && !FullTransactionIdPrecedes(p->min_safexid, p->horizon))
	{
		if (FullTransactionIdIsValid(p->feedback_horizon) &&
			!FullTransactionIdPrecedes(p->min_safexid, p->feedback_horizon))
			return "feedback_xmin";
		return "snapshot";
	}
	lag = sift_fsm_quarantine_lag(rel, p->blocks, p->standby_horizon);
	if (held && FullTransactionIdIsValid(lag) &&
		!FullTransactionIdPrecedes(p->min_safexid, lag))
		return "safety_window";
	if (p->struct_replay_blocked)
		return "replay_floor";
	return "none";
}

/* What keeps the quarantine of the allocator from being reused or cut: a VACUUM that reads, a standby, a snapshot older than its oldest extent, else the lock a cut did not get */
static const char *
block_cause(const SiftColMetaPageData *meta, const SiftFsmQuarantinePeek *p, const char *blocker)
{
	if (p->blocks > 0 && p->vacuum_reading)
		return "vacuum_read";
	if (strcmp(blocker, "feedback_xmin") == 0 || strcmp(blocker, "safety_window") == 0 || strcmp(blocker, "replay_floor") == 0)
		return "standby";
	if (strcmp(blocker, "snapshot") == 0)
		return "snapshot";
	if (strcmp(blocker, "structural_reader") == 0)
		return "vacuum_read";
	return meta->shrink_blocked > 0 ? "lock" : "none";
}

static const Oid shrink_detail_types[8] = {
	INT8OID, XID8OID, XID8OID, XID8OID, BOOLOID, TEXTOID, TEXTOID, TEXTOID
};

/* sift_internal.shrink_detail(rel): the quarantine of a relation of format major 2 and what holds it, from Block 1 and the head page of the queue */
Datum
sift_shrink_detail(PG_FUNCTION_ARGS)
{
	SiftApiRel	r;
	TupleDesc	desc;
	TypeFuncClass kind = get_call_result_type(fcinfo, NULL, &desc);
	Relation	rel = open_inspected(PG_GETARG_OID(0), &r);

	SIFT_INVARIANT(kind == TYPEFUNC_COMPOSITE, "sift_internal.shrink_detail must return a row");
	sift_api_check_desc(desc, shrink_detail_types, 6, 8);
	if (r.peek.status == SIFT_FMT_EMPTY)
	{
		sift_api_close(&r, AccessShareLock);
		PG_RETURN_NULL();
	}
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	SiftFsmQuarantinePeek p = sift_fsm_quarantine_peek(rel);
	const char *blocker = reclaim_blocker(rel, &p);
	const char *cause = block_cause(&meta, &p, blocker);
	Datum		v[8] = {
		Int64GetDatum((int64) p.blocks), FullTransactionIdGetDatum(p.min_safexid),
		FullTransactionIdGetDatum(p.horizon), FullTransactionIdGetDatum(p.standby_horizon),
		BoolGetDatum(p.vacuum_reading), CStringGetTextDatum(cause),
		CStringGetTextDatum(sift_fsm_tail_policy()), CStringGetTextDatum(blocker)
	};
	bool		nulls[8] = {
		false, !FullTransactionIdIsValid(p.min_safexid),
		!FullTransactionIdIsValid(p.horizon), !FullTransactionIdIsValid(p.standby_horizon),
		false, false, false, false
	};

	sift_api_close(&r, AccessShareLock);
	return sift_result_row(fcinfo, v, nulls);
}

/* The counts of an index of Format 2.0 as EXPLAIN (SIFT) reports them: its parts and the rows and dead rows its manifest holds */
void
sift_f2_index_stats(Relation index, SiftIndexStats *st)
{
	const SiftPlanSnapshot *v = sift_plan_cache_get(index, CurrentMemoryContext);

	for (int i = 0; i < v->npartitions; i++)
		st->segments += v->partlists[i].nparts;
	st->rows = (int64) v->total_rows;
	st->dead_rows = (int64) v->total_dead;
}
