//! A host whose loader finds no driver.
use sift_vulkan::Seat;
use sift_vulkan::adapter::list;
use std::process::Command;

const CHILD: &str = "SIFT_TEST_NO_DRIVER";

#[test]
fn a_host_without_a_driver_has_no_device() {
    if std::env::var_os(CHILD).is_some() {
        assert!(list().map_or(true, |found| found.is_empty()));
        assert!(Seat::default().follow("", true, 16 << 20).is_err());
        return;
    }
    let mut child = Command::new(std::env::current_exe().expect("the path of this test"));
    let ran =
        child.env(CHILD, "1").env("VK_DRIVER_FILES", "/nonexistent").env("VK_ICD_FILENAMES", "/nonexistent").status();
    assert!(ran.expect("the test runs again").success());
}
