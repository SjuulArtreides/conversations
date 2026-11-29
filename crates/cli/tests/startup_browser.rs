#[test]
fn isolated_real_host_startup() {
    let status = std::process::Command::new("python3")
        .args([
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/startup_browser.py"
            ),
            env!("CARGO_BIN_EXE_conversations"),
        ])
        .status()
        .unwrap();
    assert!(status.success());
}
