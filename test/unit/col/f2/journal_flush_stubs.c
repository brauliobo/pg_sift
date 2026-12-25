/* Explicit unreached in-tree test doubles for col/f2/journal_flush */
#include "core/host.h"
#include "col/am.h"
#include "col/f2/connect.h"
#include "col/f2/journal.h"
#include "col/track_hear.h"
#include "col/f2/meta.h"
#include "core/page.h"
extern uint32 sift_crc32c(const void *data, Size len);
#include "core/xlog.h"
#include "storage/bufmgr.h"
#include "test/common/pgshim.h"

static char jf_meta_page[BLCKSZ] __attribute__((aligned(8)));
static bool jf_meta_inited;

Buffer
sift_blk_read(Relation rel, BlockNumber blk, int lockmode)
{
	(void) rel;
	(void) lockmode;
	if (blk == SIFT_METAPAGE_BLKNO)
	{
		if (!jf_meta_inited)
		{
			PageHeader	ph = (PageHeader) jf_meta_page;
			SiftColMetaPageData *mp;

			memset(jf_meta_page, 0, sizeof(jf_meta_page));
			ph->pd_lower = SizeOfPageHeaderData;
			ph->pd_upper = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
			ph->pd_special = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
			ph->pd_pagesize_version = (uint16) (BLCKSZ | PG_PAGE_LAYOUT_VERSION);
			SiftPageGetOpaque(jf_meta_page)->type = SIFT_PT_META;
			SiftPageGetOpaque(jf_meta_page)->gen = 0;
			mp = (SiftColMetaPageData *) SiftPageGetData(jf_meta_page);
			mp->common.magic = SIFT_MAGIC;
			mp->common.format_major = SIFT_FORMAT2_MAJOR;
			mp->common.format_minor = SIFT_FORMAT2_MINOR;
			mp->common.am_kind = SIFT_AM_COL;
			mp->common.struct_size = sizeof(SiftColMetaPageData);
			mp->fsm_meta_blk = SIFT_FSM_BLKNO;
			mp->partdir_root_blk = SIFT_FIRST_SLAB_BLKNO;
			mp->high_water = SIFT_FIRST_SLAB_BLKNO + 16;
			mp->derived_link_blk = InvalidBlockNumber;
			mp->jrnl_blk = InvalidBlockNumber;
			SiftPageSetUsed(jf_meta_page, sizeof(SiftColMetaPageData));
			mp->common.crc32c = sift_crc32c((const uint8 *) mp + 16, sizeof(SiftColMetaPageData) - 16);
			BufferBlocks = jf_meta_page;
			jf_meta_inited = true;
		}
		return (Buffer) 1;
	}
	pgshim_unreached("sift_blk_read");
}

void
UnlockReleaseBuffer(Buffer buf)
{
	(void) buf;
}
List * sift_col_hear_find(Relation index, bool row) { pgshim_unreached("sift_col_hear_find"); }
void sift_col_hear_read(Oid heapoid, Relation index, List *trigs, Hear h[2]) { pgshim_unreached("sift_col_hear_read"); }
SiftColRel * sift_col_rel(Relation index) { pgshim_unreached("sift_col_rel"); }
const char * sift_col_track_deaf(Relation heap) { pgshim_unreached("sift_col_track_deaf"); }
bool sift_col_track_on(Relation index) { pgshim_unreached("sift_col_track_on"); }
Datum sift_conn_fill_none(Relation index, FunctionCallInfo fcinfo) { pgshim_unreached("sift_conn_fill_none"); }
void sift_f2_connect_alter(Relation heap, Relation index) { pgshim_unreached("sift_f2_connect_alter"); }
SiftJournalIdentity sift_f2_journal_resolve(Relation heap, Relation index, AttrNumber referenced_key, bool inspect_header) { pgshim_unreached("sift_f2_journal_resolve"); }
const char * sift_index_ident(Relation index) { pgshim_unreached("sift_index_ident"); }
void sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id) { pgshim_unreached("sift_page_expect"); }
void sift_page_seal(Page page) { pgshim_unreached("sift_page_seal"); }
bool sift_page_sum_ok(const Page page) { pgshim_unreached("sift_page_sum_ok"); }
void sift_ring_test_note(const char *site, uint32_t at) { pgshim_unreached("sift_ring_test_note"); }
void sift_xlog_done(SiftXlog *x) { pgshim_unreached("sift_xlog_done"); }
