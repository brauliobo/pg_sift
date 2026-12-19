/* Explicit unreached in-tree test doubles for table/f2/vm_plan_budget and table/f2/vm_scale */
#include "postgres.h"
#include "test/common/pgshim.h"

void sift_f2_pace_pages(void) { pgshim_unreached("sift_f2_pace_pages"); }
void sift_f2_pace_pay(void) { pgshim_unreached("sift_f2_pace_pay"); }
