#include "postgres.h"

#include "core/damage.h"
#include "table/f1/table.h"

/* The record of TID offset off in a write buffer page (locked or a copy); NULL when there is none */
const SiftTblRec *
sift_tbl_page_rec(Page page, uint64 gen, uint32 off)
{
	const SiftTblPageHdr *ph = TBL_PAGE(page);
	ptrdiff_t	room;
	uint16		slot;
	const SiftTblRec *rec;

	if (PageIsNew(page) || SiftPageGetOpaque(page)->type != SIFT_PT_WBUFDATA || SiftPageGetOpaque(page)->gen != gen ||
		(ph->flags & SIFT_TBL_PAGE_OVFDATA) || off < 1 || off > ph->nrows)
		return NULL;
	if (off > SIFT_TBL_MAX_OFF)
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift_table write buffer page counts %u rows, at most %d fit", ph->nrows, SIFT_TBL_MAX_OFF));
	slot = ph->slot[off - 1];
	if (slot == 0)
		return NULL;
	if (slot % _Alignof(SiftTblRec))
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift_table write buffer page holds a record at a misaligned offset"));
	room = (char *) PageGetSpecialPointer(page) - SiftPageGetData(page);
	if (room - slot < (ptrdiff_t) sizeof(SiftTblRec))
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift_table write buffer page holds a record that reaches past the page"));
	rec = (const SiftTblRec *) (SiftPageGetData(page) + slot);
	if (rec->inline_len > room - slot - sizeof(SiftTblRec))
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift_table write buffer page holds a record that reaches past the page"));
	return rec;
}
