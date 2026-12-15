//! Check the installed CLI surface in separate processes. Locale selection is
//! cached per process, and mutating the test runner's environment would race.
use std::collections::HashSet;
use std::process::Command;

fn wsm(lang: &str, args: &[&str], expected: i32) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wsm"));
    if !args.contains(&"--config") {
        // Never read the developer's installed instance or its configuration.
        command.arg("--config").arg(std::env::temp_dir().join(format!(
            "orchard-no-config-{}.toml", std::process::id()
        )));
    }
    let output = command
        .args(args)
        .env("WSM_LANG", lang)
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(expected), "{lang} {args:?}: {output:?}");
    let bytes = if expected == 0 { output.stdout } else { output.stderr };
    String::from_utf8(bytes).unwrap()
}

#[test]
fn installed_catalogs_reach_help_and_runtime_messages() {
    let mut help = HashSet::new();
    let mut listing = HashSet::new();
    for lang in ["en", "zh-CN", "hr", "de", "es", "fr", "it", "pt-BR", "pl", "ru", "ja", "ko"] {
        let text = wsm(lang, &["macos27", "startup", "--help"], 0);
        assert!(text.contains("--reopen-apps") && text.contains("off"), "{lang}: {text}");
        assert!(help.insert(text), "{lang} fell back to another language");
        let text = wsm(lang, &["--list", "--online"], 0);
        assert!(text.contains("tahoe") && text.contains("macOS 26"), "{lang}: {text}");
        assert!(listing.insert(text), "{lang} fell back to another language");
    }
}

#[test]
fn locale_fallback_preserves_input_and_program_output() {
    let args = ["safari", "--webdirver"];
    let fr = wsm("fr_FR.UTF-8", &args, 2);
    assert_eq!(fr, wsm("fr", &args, 2));
    assert!(fr.contains("--webdirver") && fr.contains("--webdriver"), "{fr}");
    assert_eq!(wsm("xx", &args, 2), wsm("en", &args, 2));
    assert_eq!(wsm("ko", &["--version"], 0), wsm("en", &["--version"], 0));
}

#[test]
fn runtime_errors_use_the_same_heading_as_parse_errors() {
    for (lang, heading) in [("en", "Error"), ("de", "Fehler"), ("fr", "Erreur"), ("ja", "エラー")] {
        let output = Command::new(env!("CARGO_BIN_EXE_wsm"))
            .args(["--instance", "INVALID*", "path", "example"])
            .env("WSM_LANG", lang)
            .env("RUST_LIB_BACKTRACE", "0")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(text.starts_with(heading) && text.contains("INVALID*"), "{lang}: {text}");
    }
}

#[test]
fn unavailable_daemon_still_returns_machine_readable_status() {
    let path = std::env::temp_dir().join(format!(
        "orchard-cli-{}.toml", wsm_integration::random_token_hex(8).unwrap()
    ));
    let mut config = wsm_core::WsmConfig::default();
    config.daemon.control_addr = "127.0.0.1:0".to_owned();
    config.save(&path).unwrap();
    let text = wsm("ja", &["--config", path.to_str().unwrap(), "status", "--json"], 0);
    std::fs::remove_file(path).unwrap();
    let response: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(response["Status"]["state"], "Unknown");
    assert_eq!(response["Status"]["daemon_available"], false);
}
