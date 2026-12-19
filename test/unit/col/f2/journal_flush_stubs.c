/* Explicit unreached in-tree test doubles for col/f2/journal_flush */
#include "core/host.h"
#include "col/am.h"
#include "col/f2/connect.h"
#include "col/f2/journal.h"
#include "col/track_hear.h"
#include "core/page.h"
#include "core/xlog.h"
#include "test/common/pgshim.h"

Buffer sift_blk_read(Relation rel, BlockNumber blk, int lockmode) { pgshim_unreached("sift_blk_read"); }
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
