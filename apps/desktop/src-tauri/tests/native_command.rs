use opennavo_desktop_lib::{native_command, uninstall::identity::command, updater::admin};
use std::{path::Path, time::Duration};

#[test]
fn successful_warnings_do_not_contaminate_xml_file_lists_or_numbers() {
    // The shell is a test fixture, never a production command backend.
    let run = |script| command("/bin/sh", &["-c", script], Duration::from_secs(3)).unwrap();
    let xml =
        run("printf '<plist version=\"1.0\"><dict/></plist>'; printf 'deprecated command\n' >&2");
    assert!(plist::Value::from_reader_xml(xml.stdout.as_bytes()).is_ok());
    assert!(xml.stderr.contains("deprecated"));
    let listing = run("printf 'Example.app/Contents/Info.plist\n'; printf 'archive warning\n' >&2");
    let info =
        br#"<pkg-info install-location="/Applications"><bundle id="org.example.App"/></pkg-info>"#;
    assert!(
        admin::store_payload_scope(
            info,
            &listing.stdout,
            Path::new("/Applications/Example.app"),
            "org.example.App"
        )
        .is_ok()
    );
    let arm = run("printf '1\n'; printf 'diagnostic\n' >&2");
    assert_eq!(arm.stdout.trim(), "1");
    let signing = run("printf 'designated => fixture\n'; printf 'TeamIdentifier=TESTTEAM01\n' >&2");
    assert!(
        signing
            .text()
            .contains("designated => fixture\nTeamIdentifier=TESTTEAM01")
    );
}

#[test]
fn failed_commands_preserve_exit_code_and_bounded_stderr() {
    let error = command(
        "/bin/sh",
        &[
            "-c",
            "printf 'installer failed\n'; printf 'mount denied\n' >&2; exit 7",
        ],
        Duration::from_secs(3),
    )
    .unwrap_err();
    assert_eq!(error.message, "command_exit");
    let detail: serde_json::Value = serde_json::from_str(error.detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail["exitCode"], 7);
    assert_eq!(detail["stdout"], "installer failed\n");
    assert_eq!(detail["stderr"], "mount denied\n");
    let output = native_command::output(
        "/bin/sh",
        &["-c", "printf 'assessments disabled\n' >&2; exit 1"],
        Duration::from_secs(3),
    )
    .unwrap();
    assert_eq!(output.code, Some(1));
    assert_eq!(output.stderr.trim(), "assessments disabled");
}

#[test]
fn oversized_output_is_rejected_instead_of_parsing_a_truncated_document() {
    let error = command(
        "/usr/bin/head",
        &["-c", "4194305", "/dev/zero"],
        Duration::from_secs(3),
    )
    .unwrap_err();
    assert_eq!(error.message, "command_output_limit");
    let detail: serde_json::Value = serde_json::from_str(error.detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail["program"], "head");
    assert_eq!(detail["flag"], "-c");
    assert_eq!(detail["stdoutBytes"], 4_194_305);
    assert_eq!(detail["limitBytes"], 4_194_304);
}

#[test]
fn timeout_applies_to_descendants_holding_output_open_after_parent_exit() {
    let error = command(
        "/bin/sh",
        &["-c", "sleep 1 & exit 0"],
        Duration::from_millis(100),
    )
    .unwrap_err();
    assert_eq!(error.code, "E_TIMEOUT");
    let detail: serde_json::Value = serde_json::from_str(error.detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail["program"], "sh");
    assert_eq!(detail["flag"], "-c");
    assert_eq!(detail["timeoutMs"], 100);
}

#[test]
fn output_truncated_drains_large_streams_and_keeps_diagnostic_prefix() {
    let output = native_command::output_truncated(
        "/usr/bin/head",
        &["-c", "5242880", "/dev/zero"],
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(output.code, Some(0));
    assert_eq!(output.stdout.len(), 64 * 1024);

    let err_output = native_command::output_truncated(
        "/bin/sh",
        &["-c", "/usr/bin/head -c 5242880 /dev/zero >&2"],
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(err_output.code, Some(0));
    assert_eq!(err_output.stderr.len(), 64 * 1024);
}

#[test]
fn stream_stdout_lines_handles_large_listings_and_enforces_limits() {
    // Emit > 5 MiB of file paths (past the 4 MiB buffered LIMIT) and verify all lines stream cleanly.
    let count = native_command::stream_stdout_lines(
        "/usr/bin/awk",
        &[
            "BEGIN { for (i = 0; i < 90000; i++) printf \"./Example.app/Contents/Resources/item-%025d.dat\\n\", i }",
        ],
        Duration::from_secs(10),
        200_000,
        0usize,
        |seen, line| {
            assert!(line.starts_with("./Example.app/Contents/Resources/item-"));
            *seen += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(count, 90_000);

    // Callback error aborts promptly and returns the callback's own error.
    let abort_err = native_command::stream_stdout_lines(
        "/usr/bin/awk",
        &["BEGIN { for (i = 0; i < 1000000; i++) print \"line-\" i }"],
        Duration::from_secs(5),
        2_000_000,
        0usize,
        |seen, _| {
            *seen += 1;
            if *seen == 3 {
                return Err(opennavo_desktop_lib::AppError::new(
                    "E_PROTECTED",
                    "stopped_early",
                ));
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(abort_err.code, "E_PROTECTED");
    assert_eq!(abort_err.message, "stopped_early");

    // Exceeding max_lines fails with structured command_output_limit detail.
    let limit_err = native_command::stream_stdout_lines(
        "/usr/bin/awk",
        &["BEGIN { for (i = 0; i < 50; i++) print \"line-\" i }"],
        Duration::from_secs(5),
        10,
        (),
        |(), _| Ok(()),
    )
    .unwrap_err();
    assert_eq!(limit_err.message, "command_output_limit");
    let detail: serde_json::Value =
        serde_json::from_str(limit_err.detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail["program"], "awk");
    assert_eq!(detail["maxLines"], 10);

    // Non-zero exit preserves stderr and exitCode diagnostics.
    let exit_err = native_command::stream_stdout_lines(
        "/bin/sh",
        &["-c", "printf 'ok\\n'; printf 'boom\\n' >&2; exit 4"],
        Duration::from_secs(3),
        100,
        (),
        |(), _| Ok(()),
    )
    .unwrap_err();
    assert_eq!(exit_err.message, "command_exit");
    let detail: serde_json::Value =
        serde_json::from_str(exit_err.detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail["program"], "sh");
    assert_eq!(detail["exitCode"], 4);
    assert_eq!(detail["stderr"], "boom\n");

    // Timeout still applies when a descendant keeps stdout open after parent exit.
    let timeout_err = native_command::stream_stdout_lines(
        "/bin/sh",
        &["-c", "sleep 1 & exit 0"],
        Duration::from_millis(100),
        100,
        (),
        |(), _| Ok(()),
    )
    .unwrap_err();
    assert_eq!(timeout_err.code, "E_TIMEOUT");
}
