//! The clipboard helper on its own. The other X11 tests are in `src/platform/x11/tests.rs`
//! and rely on this file: only tests in this directory make Cargo build the program.

use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn the_clipboard_helper_reports_errors() {
    for (input, error) in [
        ("nonsense", "couldn't read the clipboard content"),
        ("[]", "couldn't connect to the X server"),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_bettrwrite"))
            .arg("serve-clipboard")
            .env("DISPLAY", "nonsense")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert!(!output.status.success());
        assert_eq!(output.stdout, b"");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(error), "{stderr}");
    }
}
