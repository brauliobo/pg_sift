#ifndef SIFT_XLOG_H
#define SIFT_XLOG_H
#include "core/host.h"
#include "core/page.h"
#ifndef MAX_GENERIC_XLOG_PAGES
#define MAX_GENERIC_XLOG_PAGES	4
#endif
static inline const char *
sift_page_write_violation(const char *before, const char *after)
{
	const PageHeaderData *b = (const PageHeaderData *) before,
			   *a = (const PageHeaderData *) after;
	if (a->pd_special != b->pd_special || a->pd_special != BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData)) || a->pd_upper > a->pd_special ||
		(a->pd_upper != b->pd_upper && SiftPageGetOpaque(after)->type != SIFT_PT_FSM_META))
		return "the page header's pd_special or pd_upper changed";
	if (a->pd_lower < SIFT_PAGE_DATA_OFFSET || a->pd_lower > a->pd_upper)
		return "pd_lower lies outside the payload of the page";
	if (memcmp(before + a->pd_special, after + a->pd_special, BLCKSZ - a->pd_special) != 0)
		return "a byte of the special space changed";
	if (memcmp(before + a->pd_lower, after + a->pd_lower, a->pd_upper - a->pd_lower) != 0)
		for (uint32 i = a->pd_lower; i < a->pd_upper; i++)
			if (after[i] != before[i] && after[i] != 0)
				return "a byte past pd_lower was written, which the log does not carry";
	return NULL;
}
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
extern uint64 sift_xlog_pages_written;
#endif
typedef struct SiftXlog
{
	Relation	index;
	GenericXLogState *state;
	int			n;
	Buffer		buf[MAX_GENERIC_XLOG_PAGES];
	Page		page[MAX_GENERIC_XLOG_PAGES];
	bool		full[MAX_GENERIC_XLOG_PAGES];	/* a full image: the page is built, not changed */
} SiftXlog;
static inline SiftXlog
sift_xlog_start(Relation index)
{
	return (SiftXlog) {.index = index,.state = GenericXLogStart(index)};
}
/* The working copy of the exclusively locked buffer; GENERIC_XLOG_FULL_IMAGE as for GenericXLogRegisterBuffer */
static inline Page
sift_xlog_register(SiftXlog *x, Buffer buf, int flags)
{
	Page		page;
	for (int i = 0; i < x->n; i++)
		if (x->buf[i] == buf)
			return x->page[i];
	page = GenericXLogRegisterBuffer(x->state, buf, flags);
	x->buf[x->n] = buf;
	x->page[x->n] = page;
	x->full[x->n++] = (flags & GENERIC_XLOG_FULL_IMAGE) != 0;
	return page;
}
static inline void
sift_xlog_finish(SiftXlog *x)
{
	for (int i = 0; i < x->n; i++)
	{
		const char *why = x->full[i] ? (sift_page_layout_ok(x->page[i]) ? NULL : "the page built is not laid out as a page of the index")
			: sift_page_write_violation(BufferGetPage(x->buf[i]), x->page[i]);
		if (why != NULL)
		{
			GenericXLogAbort(x->state);
			x->state = NULL;
			ereport(ERROR,	/* check-errors: allow */
					(errcode(ERRCODE_INTERNAL_ERROR),
					 errmsg("sift index \"%s\": a change of block %u was refused", RelationGetRelationName(x->index), BufferGetBlockNumber(x->buf[i])),
					 errdetail("%s.", why)));
		}
	}
	GenericXLogFinish(x->state);
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
	sift_xlog_pages_written += x->n;
#endif
	x->state = NULL;
}
static inline void
sift_xlog_abort(SiftXlog *x)
{
	if (x->state != NULL)
	{
		GenericXLogAbort(x->state);
		x->state = NULL;
	}
}
/* Unlocks and releases every buffer of the record, which is logged or dropped */
static inline void
sift_xlog_release(SiftXlog *x)
{
	for (int i = 0; i < x->n; i++)
		UnlockReleaseBuffer(x->buf[i]);
	x->n = 0;
}
static inline void
sift_xlog_abort_release(SiftXlog *x)
{
	sift_xlog_abort(x);
	sift_xlog_release(x);
}
#endif							/* SIFT_XLOG_H */
