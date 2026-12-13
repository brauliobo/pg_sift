uint64
sift_shm_tid_vm_changes(const RelFileLocator *loc, uint32 stripe, bool clear)
{
	return 0;
}

bool
sift_shm_tid_lease_floor(const RelFileLocator *loc, uint64 limit, uint64 *floor)
{
	*floor = 100;
	return true;
}

void
sift_tbl_vm_recycle_drain_runs(Relation rel)
{
}

void
sift_tbl_vm_recycle_resv_floor(Relation rel, uint64 *floor)
{
}
