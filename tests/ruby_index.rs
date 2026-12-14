#[test]
fn ruby_index_streams_large_collections_and_rejects_invalid_records() {
    let status = std::process::Command::new("ruby")
        .args(["--disable-gems", "tests/index_test.rb"])
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn ruby_sqlite_budget_validates_and_applies_configuration() {
    assert!(std::process::Command::new("ruby")
        .args(["--disable-gems", "tests/budget_test.rb"])
        .status()
        .unwrap()
        .success());
}
