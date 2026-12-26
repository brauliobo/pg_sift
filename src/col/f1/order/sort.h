/*
 * col/f1/order/sort.h - the rows of a merge that do not fit maintenance_work_mem, sorted in the order the merge reads (col/f1/order/sort.c)
 */
#ifndef SIFT_COL_ORDER_SORT_H
#define SIFT_COL_ORDER_SORT_H

#include "col/f1/enc/enc.h"

typedef struct SiftColSorter SiftColSorter;

/*
 * A sort of more rows than its memory holds goes by key ranges of its first leaf (an integer): before the first put, a sample of the rows that will come (the same calls as put, a
 * few thousand of them spread over the input) is given to sift_colsort_sample_put_scoped, and sift_colsort_sample_end(entries: the rows the sort will get) cuts the ranges when
 * they would not fit the memory of the sort (half of it: sift_colsort_may_range tells from the row count alone, before any sample, whether they might). Without them the rows go to the tuplesort as ever.
 */
extern bool sift_colsort_may_range(uint64 rows, int work_kb);

#ifdef SIFT_TESTING
extern int64 sift_test_cut_sort_rows;	/* sift._test_col_cut_sorts(): the rows the merges of this backend sorted by a sort, and the kB of temporary files it used */
extern int64 sift_test_cut_sort_disk_kb;
extern int64 sift_test_cut_sort_cut;	/* ... and the rows of an input a window of the merge cut, which the sort did not take */
#endif

#endif							/* SIFT_COL_ORDER_SORT_H */
