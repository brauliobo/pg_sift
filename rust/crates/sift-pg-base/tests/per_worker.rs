use sift_pg_base::per_worker::PerWorker;

#[test]
fn threads_write_their_own_entry_and_then_read_all() {
    let mut memory = vec![0u64; 4];
    let mut state = unsafe { PerWorker::from_raw(memory.as_mut_ptr(), memory.len()) };
    std::thread::scope(|s| {
        let shared = &state;
        for t in 0..shared.len() {
            s.spawn(move || (0..1000).for_each(|_| unsafe { *shared.own(t) += t as u64 }));
        }
    });
    let sums: Vec<u64> = std::thread::scope(|s| {
        let shared = &state;
        let readers: Vec<_> = (0..4).map(|_| s.spawn(move || unsafe { shared.sealed() }.iter().sum())).collect();
        readers.into_iter().map(|r| r.join().unwrap()).collect()
    });
    assert_eq!(sums, [6000; 4]);
    state.all_mut()[3] = 1;
    assert_eq!(memory, [0, 1000, 2000, 1]);
}

#[test]
#[should_panic(expected = "a thread without an entry")]
fn a_thread_beyond_the_run_has_no_entry() {
    let mut memory = [0u8; 2];
    let state = unsafe { PerWorker::from_raw(memory.as_mut_ptr(), memory.len()) };
    let _ = state.own(2);
}
