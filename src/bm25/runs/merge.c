/*
 * bm25/runs/merge.c - the merge of the readers of runs into a run or a segment
 * the batch of a term
 * the output of its documents and postings
 */
#include "core/host.h"
#include "core/cmp.h"
#include "bm25/runs/int.h"

void
batch_flush(Batch *bt)
{
	if (bt->n)
		sift_postw_add(bt->pw, bt->keys, bt->tf, bt->dl, bt->n, bt->haspos ? bt->pos : NULL, bt->plen);
	bt->n = 0;
	bt->poslen = 0;
}

static void
put_run_posting(Batch *bt, SiftKey key, uint8 tf, uint16 dl, const uint8 *rec, uint32 len)
{
	io_varint(bt->run, (key - bt->prev) << 1 | (tf > 1));
	if (tf > 1)
		io_put(bt->run, &tf, 1);
	io_varint(bt->run, dl);
	if (bt->haspos)
	{
		io_put(bt->run, rec, len);
		bt->termpos += len;
	}
	bt->prev = key;
}

/* rec / len: the posting's position record, ignored unless the term has positions */
void
batch_put(Batch *bt, SiftKey key, uint8 tf, uint16 dl, const uint8 *rec, uint32 len)
{
	if (bt->run)
	{
		put_run_posting(bt, key, tf, dl, rec, len);
		return;
	}
	if (bt->haspos && bt->poslen + len > bt->pos_limit)
	{
		batch_flush(bt);
		if (len > bt->pos_limit)
		{
			sift_postw_add(bt->pw, &key, &tf, &dl, 1, rec, &len);
			return;
		}
	}
	bt->keys[bt->n] = key;
	bt->tf[bt->n] = tf;
	bt->dl[bt->n] = dl;
	if (bt->haspos)
	{
		if (bt->poslen + len > bt->poscap)
		{
			bt->poscap = Min(bt->pos_limit, Max(bt->poslen + len, Max((Size) BLCKSZ, bt->poscap * 2)));
			/* check-memory: allow bounded by the posting batch budget */
			SIFT_REGROW_HUGE_IN(CurrentMemoryContext, bt->pos, bt->poscap);
		}
		memcpy(bt->pos + bt->poslen, rec, len);
		bt->plen[bt->n] = len;
		bt->poslen += len;
	}
	if (++bt->n == BATCH)
		batch_flush(bt);
}

static void
out_docs(MergeOut *mo, const SiftKey *keys, const uint16 *dl, const uint16 *fdl, int nf,
		 const int64 *attrs, const uint8 *nulls, uint16 layout, int n)
{
	if (mo->sw)
		sift_segw_add_docs_attrs(mo->sw, keys, dl, nf ? fdl : NULL, layout ? attrs : NULL, nulls, n);
	else
		for (int i = 0; i < n; mo->prev = keys[i++])
		{
			io_varint(&mo->io, keys[i] - mo->prev);
			io_varint(&mo->io, dl[i]);
			for (int f = 0; f < nf; f++)
				io_varint(&mo->io, fdl[i * nf + f]);
			if (layout)
				io_put_attrs(&mo->io, layout, attrs + i * SIFT_ATTR_COLS(layout), nulls[i]);
		}
}

/* The term's postings follow in bt: df of them, with position records when bt->haspos */
static void
out_begin_term(MergeOut *mo, Batch *bt, const char *term, int len, uint64 df)
{
	bt->n = 0;
	bt->termpos = 0;
	if (mo->sw)
	{
		bt->pw = sift_segw_begin_term(mo->sw, term, len);
		sift_postw_expect(bt->pw, df);
		return;
	}
	run_sample(&mo->io, term, len);
	io_varint(&mo->io, len);
	io_put(&mo->io, term, len);
	io_varint(&mo->io, df);
	io_varint(&mo->io, bt->haspos);
	bt->prev = 0;
}

/* All runs' docs in key order (the runs' key ranges may interleave) */
static void
report_merge_docs(const MergeOut *mo, uint64 done)
{
	RunHome    *home = mo->home;

	if (home && home->progress && home->merge_total > 0)
	{
		uint64		at = home->merge_done + done;

		/* The term pass of this merge is still ahead: do not publish the planned total yet. */
		if (at >= home->merge_total)
			at = home->merge_total - 1;
		home->progress(at, home->merge_total);
	}
}

void
runs_merge_docs(MergeOut *mo, RunReader *rd, int nruns)
{
	binaryheap *heap = binaryheap_allocate(nruns, runs_doc_heap_cmp, NULL);
	SiftKey		keys[BATCH];
	uint16		dl[BATCH];
	uint16		fdl[BATCH * SIFT_MAX_FIELDS];
	uint16		layout = nruns > 0 ? rd[0].attr_layout : 0;
	int			na = SIFT_ATTR_COLS(layout);
	int64	   *attrs = na ? palloc(BATCH * na * sizeof(int64)) : NULL;
	uint8		nulls[BATCH];
	uint64		done = 0;
	int			nf = nruns > 0 ? rd[0].nf : 0,
				n = 0;

	for (int i = 0; i < nruns; i++)
		if (runs_reader_next_doc(&rd[i]))
			binaryheap_add_unordered(heap, PointerGetDatum(&rd[i]));
	binaryheap_build(heap);
	while (!binaryheap_empty(heap))
	{
		RunReader  *top = (RunReader *) DatumGetPointer(binaryheap_first(heap));

		keys[n] = top->dkey;
		memcpy(fdl + n * nf, top->dfdl, nf * sizeof(uint16));
		if (na)
		{
			memcpy(attrs + n * na, top->attrs, na * sizeof(int64));
			nulls[n] = top->nulls;
		}
		dl[n++] = top->ddl;
		if (runs_reader_next_doc(top))
			binaryheap_replace_first(heap, PointerGetDatum(top));
		else
			binaryheap_remove_first(heap);
		if (n == BATCH)
		{
			out_docs(mo, keys, dl, fdl, nf, attrs, nulls, layout, n);
			done += n;
			report_merge_docs(mo, done);
			n = 0;
			CHECK_FOR_INTERRUPTS();
		}
	}
	if (n > 0)
		out_docs(mo, keys, dl, fdl, nf, attrs, nulls, layout, n);
	if (n > 0)
		report_merge_docs(mo, done + n);
	if (attrs)
		pfree(attrs);
	binaryheap_free(heap);
}

/* Runs to merge before the next keys are a heap, not a scan */
#define MERGE_HEAP_MIN	4

/* act[0, n) as a min-heap on the next key of each run: sift act[i] down */
static void
act_down(RunReader **act, int n, int i)
{
	RunReader  *x = act[i];

	for (int c; (c = 2 * i + 1) < n; i = c)
	{
		if (c + 1 < n && act[c + 1]->pkey < act[c]->pkey)
			c++;
		if (act[c]->pkey >= x->pkey)
			break;
		act[i] = act[c];
	}
	act[i] = x;
}

/*
 * Postings of the n runs positioned on one term in key order, in batches;
 * act is scratch for n runs. A run drains while its key stays below the
 * others', so runs with disjoint ranges cost one pass each. Many runs are
 * a heap on their next key: the limit of the run on top is the smaller of
 * the keys of its two children.
 */
static void
merge_posting(Batch *bt, RunReader *r, uint8 *buf, Size cap)
{
	if (r->sc || !bt->haspos)
	{
		batch_put(bt, r->pkey, r->ptf, r->pdl, r->prec, r->prlen);
		return;
	}
	Size n = runs_post_read(r, buf, cap);

	if (!r->pos_left)
	{
		batch_put(bt, r->pkey, r->ptf, r->pdl, buf, n);
		return;
	}
	if (bt->run)
	{
		put_run_posting(bt, r->pkey, r->ptf, r->pdl, buf, n);
		while ((n = runs_post_read(r, buf, cap)) > 0)
		{
			io_put(bt->run, buf, n);
			bt->termpos += n;
			CHECK_FOR_INTERRUPTS();
		}
	}
	else
	{
		batch_flush(bt);
		sift_postw_add_source(bt->pw, r->pkey, r->ptf, r->pdl, buf, n, runs_post_read, r);
	}
}

static void
merge_postings(Batch *bt, RunReader **cur, int n, RunReader **act)
{
	int			live = 0;
	bool		heap;
	uint8		pos[BLCKSZ];

	for (int i = 0; i < n; i++)
	{
		cur[i]->pleft = cur[i]->df;
		cur[i]->pkey = 0;
		if (runs_post_next(cur[i]))
			act[live++] = cur[i];
	}
	heap = live > MERGE_HEAP_MIN;
	for (int i = heap ? live / 2 - 1 : -1; i >= 0; i--)
		act_down(act, live, i);
	while (live > 0)
	{
		int			m = 0;
		SiftKey		limit = PG_UINT64_MAX;
		RunReader  *r;

		if (heap)
			limit = live == 1 ? limit : live == 2 ? act[1]->pkey : Min(act[1]->pkey, act[2]->pkey);
		else
		{
			for (int i = 1; i < live; i++)
				if (act[i]->pkey < act[m]->pkey)
					m = i;
			for (int i = 0; i < live; i++)
				if (i != m)
					limit = Min(limit, act[i]->pkey);
		}
		r = act[m];
		for (;;)
		{
			merge_posting(bt, r, pos, sizeof(pos));
			if (!runs_post_next(r))
			{
				act[m] = act[--live];
				break;
			}
			if (r->pkey >= limit)
				break;
		}
		if (heap && live > 0)
			act_down(act, live, 0);
		CHECK_FOR_INTERRUPTS();
	}
}

/* Merges the terms of the runs, each positioned on its first (rd->len, 0 at its end), that are below hi (NULL: all) into mo */
void
runs_merge_terms(RunReader *rd, int nruns, bool positions, MergeOut *mo, const SiftTermCut *hi)
{
	RunReader **cur = palloc(nruns * sizeof(RunReader *));
	RunReader **act = palloc(nruns * sizeof(RunReader *));
	binaryheap *heap = binaryheap_allocate(nruns, runs_reader_cmp, NULL);
	Batch	   *bt = palloc0(sizeof(Batch));
	uint32		nterms = 0;

	bt->run = mo->sw ? NULL : &mo->io;
	bt->pos_limit = batch_pos_limit(mo->budget);
	for (int i = 0; i < nruns; i++)
		if (rd[i].len)
			binaryheap_add_unordered(heap, PointerGetDatum(&rd[i]));
	binaryheap_build(heap);
	while (!binaryheap_empty(heap))
	{
		char		term[SIFT_MAX_TERM_BYTES];
		int			len = ((RunReader *) DatumGetPointer(binaryheap_first(heap)))->len,
					k = 0;
		uint64		df = 0;

		memcpy(term, ((RunReader *) DatumGetPointer(binaryheap_first(heap)))->term, len);
		if (hi && sift_term_cmp(term, len, hi->term, hi->len) >= 0)
			break;
		while (!binaryheap_empty(heap))
		{
			RunReader  *top = (RunReader *) DatumGetPointer(binaryheap_first(heap));

			if (sift_term_cmp(top->term, top->len, term, len) != 0)
				break;
			cur[k++] = top;
			binaryheap_remove_first(heap);
		}
		/* a term whose postings lack the records in some run (inline there) keeps none */
		bt->haspos = positions;
		for (int i = 0; i < k; i++)
		{
			bt->haspos &= cur[i]->thaspos;
			df += cur[i]->df;
		}
		out_begin_term(mo, bt, term, len, df);
		merge_postings(bt, cur, k, act);
		batch_flush(bt);
		if (mo->sw)
			sift_segw_end_term(mo->sw);
		else
			runs_run_note_term(mo->run, len, df, bt->termpos);
		for (int i = 0; i < k; i++)
		{
			runs_reader_next_term(cur[i]);
			if (cur[i]->len)
				binaryheap_add(heap, PointerGetDatum(cur[i]));
		}
		TEST_MERGE_TERM(++nterms, df);
		if (nterms % 1024 == 0)
			CHECK_FOR_INTERRUPTS();
	}
}

/* Merges the docs and the terms of the opened runs into mo */
void
runs_merge_readers(RunReader *rd, int nruns, bool positions, MergeOut *mo)
{
	runs_merge_docs(mo, rd, nruns);
	for (int i = 0; i < nruns; i++)
		runs_reader_next_term(&rd[i]);
	runs_merge_terms(rd, nruns, positions, mo, NULL);
}
