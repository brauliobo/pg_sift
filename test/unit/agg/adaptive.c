#include "postgres.h"

#include "agg/adaptive_cases.h"
#include "test/common/check.h"

int
main(void)
{
	AdaptiveCheck order = check_order();
	SipAdaptCheck c;

	SIFT_CHECK(order.best_first && order.bad == 0 && order.reorders == 1);
	SIFT_CHECK(order.stable && order.followed && order.explored && order.sparse);
	sift_cpu_init();
	c = check_sip_adapt(100, 100, 90, 90);
	SIFT_CHECK(c.probed <= 32768 && c.probed * 100 / c.total == 3);
	SIFT_CHECK(c.disables == 1 && c.reenables == 0 && c.disabled && c.prunes && c.missed == 0);
	c = check_sip_adapt(100, 100, 5, 5);
	SIFT_CHECK(c.probed == c.total && c.disables == 0 && !c.disabled && c.missed == 0);
	c = check_sip_adapt(216, 16, 95, 2);
	SIFT_CHECK(c.disables == 1 && c.reenables >= 1 && !c.disabled && c.rejected >= 85 && c.missed == 0);
	c = check_sip_adapt(300, 300, 80, 80);
	SIFT_CHECK(c.disables == 1 && c.reenables == 0 && c.disabled && c.probed * 100 / c.total < 10);
	return 0;
}
