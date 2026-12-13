#ifndef SIFT_F2_JOURNAL_SLOT_H
#define SIFT_F2_JOURNAL_SLOT_H

static SiftKeyJrnlSummary *
slot_summary(Page page)
{
	return (SiftKeyJrnlSummary *) &JP(page)->rec[JP(page)->nrec];
}

static SiftKeyJrnlSummary
slot_stats(Page page)
{
	if (JP(page)->version & SIFT_KJ_SUMMARY)
		return *slot_summary(page);
	return (SiftKeyJrnlSummary) {.attrs = JP(page)->nrec ? UINT64_MAX : 0};
}

static void
slot_finish(Page page, SiftKeyJrnlSummary summary, bool clean)
{
	SiftKeyJrnlPage *jp = JP(page);

	JP(page)->version = SIFT_KJ_VERSION | SIFT_KJ_SUMMARY | (clean ? SIFT_KJ_CLEAN : 0);
	*slot_summary(page) = summary;
	SiftPageSetUsed(page, offsetof(SiftKeyJrnlPage, rec) + (jp->nrec + 1) * sizeof(SiftKeyJrnlRec));
	sift_page_seal(page);
}

static void
slot_seal(Page page)
{
	slot_finish(page, (SiftKeyJrnlSummary) {0}, true);
}

static bool
slot_valid(Page page)
{
	bool		has = (JP(page)->version & SIFT_KJ_SUMMARY) != 0;
	uint32		end = offsetof(SiftKeyJrnlPage, rec) + (JP(page)->nrec + has) * sizeof(SiftKeyJrnlRec);

	return end <= SIFT_PAGE_PAYLOAD && end == SiftPageGetUsed(page) && (has || !(JP(page)->version & SIFT_KJ_CLEAN));
}

#endif
