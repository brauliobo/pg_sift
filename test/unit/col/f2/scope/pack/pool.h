int			max_parallel_maintenance_workers = 0;
static bool g_par_pool_enabled = false;
static bool g_par_pool_busy = false;
static Size g_mock_maint_budget = (Size) (64 << 20);
static atomic_uint_fast64_t g_par_pool_dispatches;

typedef struct MockPoolArg
{
	SiftParJobFn fn;
	void	   *ctx;
	int			worker;
} MockPoolArg;

static pthread_t g_mock_tids[16];
static MockPoolArg g_mock_args[16];
static int	g_mock_nhelpers = 0;

static void *
mock_pool_worker(void *p)
{
	MockPoolArg *a = p;

	sift_test_in_worker = true;
	sift_colz_thread_init();
	a->fn(a->worker, a->ctx);
	sift_colz_thread_fini();
	return NULL;
}

BackendType MyBackendType = B_BACKEND;
static bool g_paced;

bool
sift_worker_paced(void)
{
	return g_paced;
}

static void
check_maintenance_stays_serial(void)
{
	g_par_pool_enabled = true;
	max_parallel_maintenance_workers = 4;
	SIFT_CHECK(sift_scope_pack_par_ready(64));
	g_paced = true;
	SIFT_CHECK(!sift_scope_pack_par_ready(64));
	g_paced = false;
	MyBackendType = B_AUTOVAC_WORKER;
	SIFT_CHECK(!sift_scope_pack_par_ready(64));
	MyBackendType = B_BACKEND;
	g_par_pool_enabled = false;
	max_parallel_maintenance_workers = 0;
}

bool
sift_par_pool_usable(void)
{
	return g_par_pool_enabled;
}

bool
sift_par_pool_busy(void)
{
	return g_par_pool_busy;
}

void
sift_par_pool_start(int nthreads, SiftParJobFn fn, SiftParStopFn stop, void *ctx)
{
	int			helpers = Min(nthreads - 1, 16);

	(void) stop;
	SIFT_CHECK(g_par_pool_enabled && !g_par_pool_busy && nthreads >= 2);
	g_par_pool_busy = true;
	g_mock_nhelpers = helpers;
	atomic_fetch_add_explicit(&g_par_pool_dispatches, 1, memory_order_relaxed);
	for (int i = 0; i < helpers; i++)
	{
		g_mock_args[i] = (MockPoolArg) {.fn = fn, .ctx = ctx, .worker = i + 1};
		SIFT_CHECK(pthread_create(&g_mock_tids[i], NULL, mock_pool_worker, &g_mock_args[i]) == 0);
	}
}

void
sift_par_pool_wait(void)
{
	for (int i = 0; i < g_mock_nhelpers; i++)
		SIFT_CHECK(pthread_join(g_mock_tids[i], NULL) == 0);
	g_mock_nhelpers = 0;
	g_par_pool_busy = false;
}

void
sift_par_pool_drain(void)
{
	sift_par_pool_wait();
}
