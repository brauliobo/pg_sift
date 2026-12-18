#ifndef SIFT_F2_JOURNAL_SLOT_H
#define SIFT_F2_JOURNAL_SLOT_H

#define KJ_GEN			1
#define JH(p)			((SiftKeyJrnlHeader *) SiftPageGetData(p))
#define JP(p)			((SiftKeyJrnlPage *) SiftPageGetData(p))

static inline uint16
slot_ver(const SiftKeyJrnlPage *jp)
{
	return jp->version & SIFT_KJ_VER_MASK;
}

static inline bool
slot_is_v2(const SiftKeyJrnlPage *jp)
{
	return slot_ver(jp) == SIFT_KJ_VERSION_V2;
}

static inline size_t
slot_rec_size(const SiftKeyJrnlPage *jp)
{
	return slot_is_v2(jp) ? sizeof(SiftKeyJrnlEdit) : sizeof(SiftKeyJrnlRec);
}

static inline uint16
slot_cap(const SiftKeyJrnlPage *jp)
{
	return slot_is_v2(jp) ? (uint16) SIFT_KJ_V2_CAP : (uint16) SIFT_KJ_CAP;
}

static inline uint16
slot_max_nrec(const SiftKeyJrnlPage *jp)
{
	return slot_is_v2(jp) ? (uint16) SIFT_KJ_V2_CAP : (uint16) SIFT_KJ_LEGACY_CAP;
}

static inline SiftKeyJrnlEdit *
slot_edits(SiftKeyJrnlPage *jp)
{
	return (SiftKeyJrnlEdit *) (void *) jp->rec;
}

static inline const SiftKeyJrnlEdit *
slot_edits_const(const SiftKeyJrnlPage *jp)
{
	return (const SiftKeyJrnlEdit *) (const void *) jp->rec;
}

static inline TransactionId
slot_xid_at(const SiftKeyJrnlPage *jp, int i)
{
	return slot_is_v2(jp) ? slot_edits_const(jp)[i].xid : jp->rec[i].xid;
}

static inline void
slot_copy_at(SiftKeyJrnlPage *jp, int dst, int src)
{
	if (slot_is_v2(jp))
		slot_edits(jp)[dst] = slot_edits(jp)[src];
	else
		jp->rec[dst] = jp->rec[src];
}

static inline void
kj_legacy_decode_fields(uint32 kind, int64 key, TransactionId xid, SiftKeyJrnlEdit *out)
{
	const uint32 base = sift_kj_base_kind(kind);
	const uint32 sig = sift_kj_spec_sig(kind);

	*out = (SiftKeyJrnlEdit) {.xid = xid, .spec = sig};
	switch (base)
	{
		case SIFT_KJ_ADD:
			out->operation = SIFT_KJ_OP_INSERT;
			out->domain = SIFT_KJ_DOM_UNKEYED;
			out->flags = SIFT_KJ_FL_AFTER;
			out->after_key = key;
			break;
		case SIFT_KJ_INS:
			out->operation = SIFT_KJ_OP_INSERT;
			out->domain = SIFT_KJ_DOM_ENTITY;
			out->flags = SIFT_KJ_FL_AFTER | (sig != 0 ? SIFT_KJ_FL_COMPLETE : 0);
			out->after_key = key;
			break;
		case SIFT_KJ_MAP:
			out->operation = SIFT_KJ_OP_UPDATE;
			out->domain = SIFT_KJ_DOM_MAPPING;
			out->flags = SIFT_KJ_FL_BEFORE | SIFT_KJ_FL_COMPLETE;
			out->before_key = key;
			break;
		case SIFT_KJ_MAP_COV:
			out->operation = SIFT_KJ_OP_UPDATE;
			out->domain = SIFT_KJ_DOM_MAPPING;
			out->flags = SIFT_KJ_FL_COMPLETE;
			break;
		default:
			out->operation = SIFT_KJ_OP_UPDATE;
			out->domain = SIFT_KJ_DOM_ENTITY;
			out->flags = SIFT_KJ_FL_BEFORE | (sig != 0 ? SIFT_KJ_FL_COMPLETE : 0);
			out->before_key = key;
			break;
	}
}

static inline void
slot_decode_edit(const SiftKeyJrnlPage *jp, int i, SiftKeyJrnlEdit *out)
{
	if (slot_is_v2(jp))
		*out = slot_edits_const(jp)[i];
	else
		kj_legacy_decode_fields(jp->rec[i].kind, jp->rec[i].key, jp->rec[i].xid, out);
}

static inline SiftKeyJrnlSummary *
slot_summary(Page page)
{
	SiftKeyJrnlPage *jp = JP(page);

	return (SiftKeyJrnlSummary *) ((char *) jp->rec + (size_t) jp->nrec * slot_rec_size(jp));
}

static inline SiftKeyJrnlSummary
slot_stats(Page page)
{
	if (JP(page)->version & SIFT_KJ_SUMMARY)
		return *slot_summary(page);
	return (SiftKeyJrnlSummary) {.attrs = JP(page)->nrec ? UINT64_MAX : 0};
}

static inline void
slot_finish(Page page, SiftKeyJrnlSummary summary, bool clean)
{
	SiftKeyJrnlPage *jp = JP(page);
	const uint16 ver = slot_ver(jp);

	jp->version = ver | SIFT_KJ_SUMMARY | (clean ? SIFT_KJ_CLEAN : 0);
	*slot_summary(page) = summary;
	SiftPageSetUsed(page, offsetof(SiftKeyJrnlPage, rec) +
					(uint32) ((size_t) jp->nrec * slot_rec_size(jp) + sizeof(SiftKeyJrnlSummary)));
	sift_page_seal(page);
}

static inline void
slot_seal(Page page)
{
	slot_finish(page, (SiftKeyJrnlSummary) {0}, true);
}

static inline bool
slot_valid(Page page)
{
	const SiftKeyJrnlPage *jp = JP(page);
	const uint16 ver = slot_ver(jp);
	const bool	has = (jp->version & SIFT_KJ_SUMMARY) != 0;
	const size_t rsz = ver == SIFT_KJ_VERSION_V2 ? sizeof(SiftKeyJrnlEdit) : sizeof(SiftKeyJrnlRec);
	const size_t end = offsetof(SiftKeyJrnlPage, rec) + (size_t) jp->nrec * rsz +
		(has ? sizeof(SiftKeyJrnlSummary) : 0);

	return (ver == SIFT_KJ_VERSION_LEGACY || ver == SIFT_KJ_VERSION_V2) &&
		end <= SIFT_PAGE_PAYLOAD && end == SiftPageGetUsed(page) &&
		(has || !(jp->version & SIFT_KJ_CLEAN));
}

static inline void
header_seal(Page page)
{
	SiftPageSetUsed(page, sizeof(SiftKeyJrnlHeader));
	sift_page_seal(page);
}

static inline void
page_init(Page page, uint16 version, uint64 lineage)
{
	sift_page_init_part(page, SIFT_PT_KEYJRNL, KJ_GEN, 0);
	JP(page)->magic = SIFT_KJ_MAGIC;
	JP(page)->version = version;
	JP(page)->lineage = lineage;
}

static inline TransactionId
age_horizon(void)
{
	TransactionId h = ReadNextTransactionId() - SIFT_KJ_AGE_MAX;

	return TransactionIdIsNormal(h) ? h : MaxTransactionId;
}

static inline TransactionId
later(TransactionId a, TransactionId b)
{
	return !TransactionIdIsNormal(a) || (TransactionIdIsNormal(b) && TransactionIdFollows(b, a)) ? b : a;
}

static inline void
journal_hint_update(Relation index, uint16 bit, bool full)
{
	if (full)
		sift_col_rel(index)->journal_full_mask |= bit;
	else
		sift_col_rel(index)->journal_full_mask &= (uint16) ~bit;
}

typedef struct XidMemo
{
	TransactionId xid[64];
	bool		aborted[64];
} XidMemo;

static inline bool
xid_aborted(XidMemo *m, TransactionId xid)
{
	int			s = xid % lengthof(m->xid);

	if (m->xid[s] != xid)
	{
		m->aborted[s] = !TransactionIdIsCurrentTransactionId(xid) && !TransactionIdIsInProgress(xid) && !TransactionIdDidCommit(xid);
		m->xid[s] = xid;
	}
	return m->aborted[s];
}

static inline void
summary_add(SiftKeyJrnlSummary *s, TransactionId xid, uint64 attrs)
{
	if (!TransactionIdIsNormal(s->min_xid) || TransactionIdPrecedes(xid, s->min_xid))
		s->min_xid = xid;
	s->max_xid = later(s->max_xid, xid);
	s->attrs |= attrs;
}

#endif
