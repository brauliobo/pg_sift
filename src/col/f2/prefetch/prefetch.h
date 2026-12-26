/*
 * col/f2/prefetch/prefetch.h - the pages of a part that a scan is about to read, found from the granules the key marks leave, so that the reads of a cold part are asked of the storage together
 * (one ReadStream over many blocks, which io_uring or the I/O workers take as a queue) instead of one 8 KB read after another as the scan reaches each granule.
 *
 * The plan is the granule records of the surviving spans as runs of the pages of the part's byte stream: the records of neighbouring granules lie next to each other, so a span is a few long
 * runs; a hole of a few pages between two runs is read through rather than skipped, as a seek costs more than the pages. The plan holds at most a budget of pages (what a scan may ask of the
 * storage ahead of itself), and is handed out in batches that a stream reads and releases.
 */
#ifndef SIFT_F2_PREFETCH_H
#define SIFT_F2_PREFETCH_H

#include "core/host.h"

#define SIFT_PF_MIN_PAGES			2		/* multi-granule/routed scans below this are not prefetched */
#define SIFT_PF_SINGLE_MIN_PAGES	16		/* a 1-granule window below this skips ReadStream overhead */
#define SIFT_PF_MAX_GAP_PAGES	2		/* the pages between two runs that are read through */
#define SIFT_PF_BUDGET_PAGES	8192	/* 64 MB of the stream */
#define SIFT_PF_BATCH_PAGES		256		/* the blocks one stream asks for at a time: 2 MB */

typedef struct SiftPfRun
{
	uint64		first;			/* of the part's byte stream, as a page of SIFT_PAGE_PAYLOAD bytes */
	uint32		npages;
} SiftPfRun;

typedef struct SiftPfPlan
{
	SiftPfRun  *runs;
	uint32		nruns;
	uint64		total_pages;
	uint32		cursor_run;		/* batches continue from here */
	uint32		cursor_page;
} SiftPfPlan;

#define SIFT_PF_WINDOW_GRANULES	8		/* the granules a scan asks of the storage ahead of itself when it has no key range to read whole spans of: a window, so that a selective scan reads little more than it uses */
#define SIFT_PF_FIRST_GRANULES	4
#define SIFT_PF_WINDOW_SPANS	(SIFT_PF_WINDOW_GRANULES / 2 + 1)

/* Where granule g's record lies in the section that holds the granules: false for a granule that has none */
typedef bool (*SiftPfRange) (void *ctx, uint32 g, uint64 *off, uint32 *len);

/*
 * The plan for the spans [spans[i][0], spans[i][1]) of granules, whose records are bytes of the stream from section_off on (the offsets range gives are from it). NULL when a multi-granule
 * window takes fewer than SIFT_PF_MIN_PAGES pages, or a 1-granule window takes fewer than SIFT_PF_SINGLE_MIN_PAGES pages: a stream for them would cost more than it saves.
 */
extern SiftPfPlan *sift_pf_plan(SiftPfRange range, void *ctx, uint64 section_off, uint32 page_payload, const uint32 spans[][2], int nspans);

/* The next pages of the plan, at most max of them, in ascending order: how many (0 at the end) */
extern uint32 sift_pf_batch(SiftPfPlan *plan, uint32 max, uint64 *pages);

extern void sift_pf_free(SiftPfPlan *plan);

#endif							/* SIFT_F2_PREFETCH_H */
