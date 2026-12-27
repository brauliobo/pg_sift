use sift_table_f2::options::{
    F2_HIDDEN_OPTION_NAMES, F2_OPTION_NAMES, option_default, option_kind,
};

#[test]
fn option_ids_and_cluster_defaults() {
    for (i, name) in F2_OPTION_NAMES.iter().enumerate() {
        assert_eq!(name.to_str().ok().and_then(option_kind), Some(i));
    }
    for (i, name) in F2_HIDDEN_OPTION_NAMES.iter().enumerate() {
        assert_eq!(option_kind(name), Some(100 + i));
    }
    assert_eq!(option_kind("unknown"), None);
    for (name, value, setting) in [
        ("auto_defrag", "on", Some("sift.async_maintenance")),
        ("dead_rewrite_pct", "33", Some("sift.dead_rewrite_pct")),
        ("dead_scale_factor", "-1", None),
        ("compact_l0_threshold", "-1", None),
        ("paths", "", None),
    ] {
        let default = option_default(name, 33, true);
        assert_eq!(default.value, value);
        assert_eq!(default.cluster_setting, setting);
    }
}
