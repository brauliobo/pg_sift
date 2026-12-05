/*
 * col/f1/acct.c - where the bytes of a column index or a sift_table go: sift.col_sections. One row per kind of
 * bytes, summed over the immutable segments, and the rows add up to the size of the relation (pg_relation_size) so that nothing is
 * left out: chunks and dictionaries per leaf, unit directories, zones, pre-aggregates, page overhead, headers, free blocks, the rest.
 */
#include "postgres.h"

#include "access/relation.h"
#include "funcapi.h"
#include "utils/builtins.h"
#include "utils/rel.h"

#include "col/am.h"
#include "col/f1/seg/seg.h"
#include "core/catname.h"
#include "core/inspect.h"
#include "table/f1/table.h"

typedef struct SectionRows
{
	ReturnSetInfo *rsi;
	int64		total;			/* bytes accounted so far */
} SectionRows;

static void
put_row(SectionRows *r, const char *section, const char *leaf, int64 bytes)
{
	Datum		v[3];
	bool		nulls[3] = {false, leaf == NULL, false};

	v[0] = CStringGetTextDatum(section);
	v[1] = leaf ? CStringGetTextDatum(leaf) : (Datum) 0;
	v[2] = Int64GetDatum(bytes);
	tuplestore_putvalues(r->rsi->setResult, r->rsi->setDesc, v, nulls);
	r->total += bytes;
}

/* The per-segment sums of the sections that are not per leaf */
typedef struct SegSums
{
	int64		unit_dir;		/* unit records less their chunks: directory, offsets, alignment */
	int64		dict_other;		/* DICTS less the dictionaries, the point directories and the order arrays: their headers and records */
	int64		point_dir;
	int64		order_arrays;
	int64		zones;
	int64		preagg;
	int64		sets;
	int64		runs;
	int64		hlls;
	int64		sbdir_schema;
	int64		net;			/* the pages of the net pre-aggregates of the dirty units (col/f1/seg/net.c) */
	int64		page_overhead;	/* page headers and the unused end of the last page of every stream */
	int64		headers;		/* SEGHEADER and LIVE pages */
} SegSums;

static void
add_segment(Relation rel, SiftColSegment *seg, const SiftColSchema *sc, int64 *chunks, int64 *dicts, SegSums *s)
{
	const SiftSegHeaderData *h = seg->hdr;
	int64		chunk_total = 0,
				dict_total = 0;
	uint64		stream_pages = 0,
				net_at;
	uint32		net_pages;

	for (uint32 u = 0; u < seg->nsb; u++)
	{
		SiftCUnitView v;
		uint32		len;
		const uint8 *rec = sift_cseg_unit(seg, u, &len);

		if (!sift_cunit_parse(rec, len, sc, &v))
			SIFT_CORRUPT(rel, "Unit %u of segment %llu does not parse.", u, (unsigned long long) seg->entry.gen);
		for (int c = 0; c < sc->ncols; c++)
			if (v.chunk_len[c] > 0)
			{
				chunks[c] += v.chunk_len[c];
				chunk_total += v.chunk_len[c];
			}
	}
	for (int c = 0; c < sc->ncols; c++)
	{
		int64		stored = sift_cseg_dict_stored(seg, c);

		dicts[c] += stored;
		dict_total += stored;
	}
	for (uint32 i = 0; i < h->nextents; i++)
		stream_pages += h->extents[i].nblocks;
	s->preagg += sift_cseg_preagg_bytes(seg);
	s->unit_dir += h->sections[SIFT_SEC_POSTINGS].len - chunk_total;
	s->point_dir += sift_cseg_point_bytes(seg);
	s->order_arrays += sift_cseg_gorder_bytes(seg);
	s->dict_other += h->sections[SIFT_SEC_DICT].len - dict_total - sift_cseg_point_bytes(seg) - sift_cseg_gorder_bytes(seg);
	s->sets += sift_cseg_set_bytes(seg);
	s->runs += sift_cseg_run_bytes(seg);
	s->hlls += sift_cseg_hll_bytes(seg);
	s->zones += h->sections[SIFT_SEC_DICTIDX].len - sift_cseg_preagg_bytes(seg) - sift_cseg_set_bytes(seg) - sift_cseg_run_bytes(seg) - sift_cseg_hll_bytes(seg);
	s->sbdir_schema += h->sections[SIFT_SEC_DOCMAP].len;
	net_pages = sift_cseg_net_pages(seg, &net_at);
	s->net += (int64) net_pages * BLCKSZ;
	s->page_overhead += (int64) (stream_pages - net_pages) * BLCKSZ - (int64) (h->sections[SIFT_SEC_DOCMAP].off + h->sections[SIFT_SEC_DOCMAP].len);
	s->headers += (int64) (1 + h->live_npages) * BLCKSZ;
}

/*
 * sift.col_sections(rel regclass): (section, leaf, bytes) for a sift_col index or a sift_table. Sections: chunks and dict (per leaf),
 * unit_dir, point_dir, order_arrays, dict_other (what is left of the dictionary section), zones, preagg, net (the pre-aggregates net of the dead rows, when the segments have them), sbdir_schema, page_overhead, headers, free, other (the metapage, directory, free list pages and the
 * segments that are not column segments: the write buffer, tombstones). The bytes of all rows add up to pg_relation_size(rel).
 */
static Datum
sections(FunctionCallInfo fcinfo, int64 only_gen)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	SiftDirSnapshot *snap;
	SectionRows r = {.rsi = rsi};
	SegSums		s = {0};
	const SiftColSchema *sc = NULL;
	int64	   *chunks = NULL,
			   *dicts = NULL;
	SiftFreeStats fs;
	int64		size;

	if (!(rel->rd_rel->relkind == RELKIND_INDEX ? sift_col_is_index(rel) : rel->rd_rel->relkind == RELKIND_RELATION && sift_tbl_is_table(rel)))
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a sift_col index or a sift_table", RelationGetRelationName(rel))));
	if (rel->rd_rel->relkind == RELKIND_INDEX)
		sift_inspect_require_ready(rel);
	sift_check_inspect(RelationGetRelid(rel));
	InitMaterializedSRF(fcinfo, 0);
	if (RelationGetNumberOfBlocks(rel) == 0)	/* a sift_table nothing was written to has no metapage */
	{
		relation_close(rel, AccessShareLock);
		return (Datum) 0;
	}
	snap = sift_dir_read(rel);
	for (int i = 0; i < snap->nsegs; i++)
	{
		SiftColSegment *seg;

		if (snap->segs[i].kind != SIFT_SEG_IMMUTABLE || (only_gen != 0 && snap->segs[i].gen != only_gen))
			continue;
		seg = sift_cseg_open(rel, &snap->segs[i], CurrentMemoryContext);
		if (sc == NULL)
		{
			sc = seg->schema;
			chunks = palloc0(sc->ncols * sizeof(int64));
			dicts = palloc0(sc->ncols * sizeof(int64));
		}
		add_segment(rel, seg, sc, chunks, dicts, &s);
		sift_cseg_close(seg);
	}
	for (int c = 0; sc && c < sc->ncols; c++)
	{
		put_row(&r, "chunks", sift_col_leaf_name(rel, &sc->cols[c]), chunks[c]);
		if (dicts[c] > 0)
			put_row(&r, "dict", sift_col_leaf_name(rel, &sc->cols[c]), dicts[c]);
	}
	put_row(&r, "unit_dir", NULL, s.unit_dir);
	if (s.point_dir > 0)
		put_row(&r, "point_dir", NULL, s.point_dir);
	if (s.order_arrays > 0)
		put_row(&r, "order_arrays", NULL, s.order_arrays);
	put_row(&r, "dict_other", NULL, s.dict_other);
	put_row(&r, "zones", NULL, s.zones);
	put_row(&r, "preagg", NULL, s.preagg);
	if (s.sets > 0)
		put_row(&r, "sets", NULL, s.sets);
	if (s.runs > 0)
		put_row(&r, "runs", NULL, s.runs);
	if (s.hlls > 0)
		put_row(&r, "sketches", NULL, s.hlls);
	if (s.net > 0)
		put_row(&r, "net", NULL, s.net);
	put_row(&r, "sbdir_schema", NULL, s.sbdir_schema);
	put_row(&r, "page_overhead", NULL, s.page_overhead);
	put_row(&r, "headers", NULL, s.headers);
	if (only_gen != 0)
	{
		relation_close(rel, AccessShareLock);
		return (Datum) 0;
	}
	fs = sift_store_free_stats(rel);
	put_row(&r, "free", NULL, fs.blocks * BLCKSZ);
	size = (int64) RelationGetNumberOfBlocks(rel) * BLCKSZ;
	put_row(&r, "other", NULL, size - r.total);
	relation_close(rel, AccessShareLock);
	return (Datum) 0;
}

Datum
sift_col_f1_sections(PG_FUNCTION_ARGS)
{
	return sections(fcinfo, 0);
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_col_sections);

/* sift._test_col_sections(index, gen): the sections of the segment of that generation alone, without the free and other rows */
Datum
sift_test_col_sections(PG_FUNCTION_ARGS)
{
	return sections(fcinfo, PG_GETARG_INT64(1));
}
#endif
