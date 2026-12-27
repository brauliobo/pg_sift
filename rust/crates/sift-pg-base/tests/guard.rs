use sift_host::SiftError;
use sift_pg_base::guard::{SiftStatus, host_out, host_try, result_out};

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

#[test]
fn host_output_is_returned_only_on_success() {
    let result = host_out(7, |out, eb| {
        *out += 1;
        let nested = host_out(0, |partial, inner| {
            *partial = 42;
            inner.arg0 = 12;
            inner.arg1 = 3;
            SiftStatus::ErrArenaFull
        });
        assert!(matches!(
            nested,
            Err(SiftError::ArenaFull {
                requested: 12,
                remaining: 3
            })
        ));
        assert_eq!(eb.arg0, 0);
        SiftStatus::Ok
    });
    assert!(matches!(result, Ok(8)));
}

#[test]
fn typed_output_preserves_rust_errors() {
    let result = result_out(false, |out| {
        *out = true;
        Err(SiftError::ArenaFull {
            requested: 8,
            remaining: 2,
        })
    });
    assert!(matches!(
        result,
        Err(SiftError::ArenaFull {
            requested: 8,
            remaining: 2
        })
    ));
}
