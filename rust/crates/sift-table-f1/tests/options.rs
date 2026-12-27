use sift_table_f1::options::{F1OptId, OPTION_NAMES, check_int, format_int_text};

#[test]
fn format_options_with_postgres_units() {
    for (value, unit, text) in [
        (0, 1, "0"),
        (0, 2, "0"),
        (1024, 0, "1024"),
        (1023, 1, "1023kB"),
        (1024, 1, "1MB"),
        (1 << 20, 1, "1GB"),
        (1023, 2, "1023MB"),
        (1024, 2, "1GB"),
    ] {
        assert_eq!(format_int_text(value, unit), text);
    }
}

#[test]
fn range_checks_use_the_host_limit_and_backpressure_threshold() {
    let buffer = F1OptId::WriteBufferLimit;
    let pressure = F1OptId::Backpressure;
    assert_eq!(OPTION_NAMES[buffer as usize], c"write_buffer_limit");
    assert_eq!(OPTION_NAMES[pressure as usize], c"backpressure");
    for (id, min, max, value, valid) in [
        (buffer, 64, 8192, 63, false),
        (buffer, 64, 8192, 64, true),
        (buffer, 64, 8192, 8192, true),
        (buffer, 64, 8192, 8193, false),
        (pressure, 0, 99, 0, true),
        (pressure, 0, 99, 1, false),
        (pressure, 0, 99, 50, false),
        (pressure, 0, 99, 51, true),
        (pressure, 0, 99, 100, false),
    ] {
        assert_eq!(check_int(id as i32, value, min, max).is_ok(), valid);
    }
}
