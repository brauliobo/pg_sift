# The bounds of the window executors at any work_mem: the ring of agg/window.c, the pending rows of agg/win/datebin.c and the carry of agg/win/carry.c stay within one palloc and spill past it.
