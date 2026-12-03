// EXPECTED: clean. A test-only file may drive the real tool on purpose.
fn _example() {
    let _ = std::process::Command::new("gpg").args(["--gen-key"]).output();
}
