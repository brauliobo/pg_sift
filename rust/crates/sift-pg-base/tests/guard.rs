use sift_host::SiftError;
use sift_pg_base::guard::{SiftStatus, host_try};

#[test]
fn nested_host_errors_preserve_outer_buffers() {
    fn descend(level: u32) {
        let result = host_try(|eb| {
            assert_eq!(eb.arg0, 0);
            eb.arg0 = level;
            if level > 1 {
                descend(level - 1);
            }
            SiftStatus::ErrArenaFull
        });
        assert!(
            matches!(result, Err(SiftError::ArenaFull { requested, .. }) if requested == level)
        );
    }

    descend(17);
    descend(1);
}
