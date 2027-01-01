use core::cell::RefCell;

sift_pg_base::pg_backend_local! {
    static SEEN: RefCell<Vec<u32>> = RefCell::default();
}

#[test]
fn each_thread_of_a_test_build_has_its_own_value() {
    for thread in 0..2 {
        std::thread::spawn(move || {
            SEEN.with(|seen| seen.borrow_mut().push(thread));
            SEEN.with(|seen| assert_eq!(*seen.borrow(), [thread]));
        })
        .join()
        .expect("each thread starts from an empty value");
    }
}
