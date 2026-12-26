use std::process::Command;

#[test]
fn unsupported_restart_is_rejected_before_opening_files() {
    let dir = tempfile::tempdir().unwrap();
    for flag in [
        vec!["--resume"],
        vec!["--checkpoint", "state.json"],
        vec!["--checkpoint", "state.json", "--resume"],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
            .current_dir(dir.path())
            .args(["optimize", "input.mbtiles", "--style", "style.json"])
            .args(flag)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr)
                .contains("checkpoint and resume are not supported")
        );
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }
}
