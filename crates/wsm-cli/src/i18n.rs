//! Localize Orchard UI text before interpolating values. Commands, child output and
//! structured protocols never pass through the translation catalog.
use std::collections::HashMap;
use std::fmt::Display;
use std::sync::LazyLock;
use wsm_core::locale::render;

type Catalog = HashMap<String, String>;

pub(crate) fn language() -> &'static str {
    wsm_core::locale::messages().language
}

fn catalog(language: &str) -> Catalog {
    let data = match language {
        "zh" => include_str!("../locales/zh.json"),
        "hr" => include_str!("../locales/hr.json"),
        "de" => include_str!("../locales/de.json"),
        "es" => include_str!("../locales/es.json"),
        "fr" => include_str!("../locales/fr.json"),
        "it" => include_str!("../locales/it.json"),
        "pt" => include_str!("../locales/pt.json"),
        "pl" => include_str!("../locales/pl.json"),
        "ru" => include_str!("../locales/ru.json"),
        "ja" => include_str!("../locales/ja.json"),
        "ko" => include_str!("../locales/ko.json"),
        _ => return Catalog::new(),
    };
    serde_json::from_str(data).unwrap_or_default()
}

pub(crate) fn translate(english: &str) -> &str {
    static CURRENT: LazyLock<Catalog> = LazyLock::new(|| catalog(language()));
    CURRENT.get(english).map(String::as_str).unwrap_or(english)
}

pub(crate) const fn parameter_count(text: &str) -> usize {
    let bytes = text.as_bytes();
    let (mut i, mut count) = (0, 0);
    while i + 1 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] == b'}' {
            count += 1;
        }
        i += 1;
    }
    count
}

pub(crate) fn format_message(english: &str, values: &[&dyn Display]) -> String {
    let localized = translate(english);
    let template = if localized.matches("{}").count() == values.len() {
        localized
    } else {
        english
    };
    render(template, values)
}

macro_rules! tr {
    ($template:literal $(,)?) => {
        $crate::i18n::translate($template)
    };
    ($template:literal, $($value:expr),+ $(,)?) => {{
        const {
            assert!($crate::i18n::parameter_count($template) == [$(stringify!($value)),+].len());
        }
        $crate::i18n::format_message($template, &[$(&$value),+])
    }};
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn check_command(cmd: &clap::Command, lang: &str, messages: &Catalog) {
        for text in [cmd.get_about(), cmd.get_long_about()].into_iter().flatten()
            .chain(cmd.get_arguments().flat_map(|arg| [arg.get_help(), arg.get_long_help()]).flatten())
        {
            let key = text.to_string();
            assert!(messages.contains_key(&key), "{lang} missing help for {key:?}");
        }
        for sub in cmd.get_subcommands() {
            check_command(sub, lang, messages);
        }
    }

    fn check_literals(key: &str, text: &str, lang: &str) {
        for literal in key.split('`').skip(1).step_by(2) {
            assert!(text.contains(literal), "{lang}: {literal} missing from {text}");
        }
        let tokens = |c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_');
        for word in key.split(tokens) {
            if word.starts_with("WSM_") || word.starts_with("ORCHARD_")
                || word.strip_prefix("--").is_some_and(|s| s.starts_with(|c: char| c.is_ascii_alphabetic()))
            {
                assert!(text.split(tokens).any(|part| part == word), "{lang}: {word} missing from {text}");
            }
        }
        // A command can itself contain a version (e.g. wsm macos27). A single
        // occurrence there should not hide a changed macOS version in the prose.
        let non_digit = |c: char| !c.is_ascii_digit();
        for suffix in key.split("macOS ").skip(1) {
            let version = suffix.split(non_digit).next().unwrap_or_default();
            if !version.is_empty() {
                let count = |s: &str| s.split(non_digit).filter(|v| *v == version).count();
                assert!(count(text) >= count(key), "{lang}: macOS {version} missing from {text}");
            }
        }
        if key.contains("Type yes") || key.contains("Type \"yes\"") {
            assert!(text.split(tokens).any(|part| part == "yes"), "{lang}: {text}");
        }
    }

    #[test]
    fn all_catalogs_cover_the_cli_and_preserve_parameters() {
        let reference = catalog("de");
        let cmd = crate::Cli::command();
        for lang in ["zh", "hr", "de", "es", "fr", "it", "pt", "pl", "ru", "ja", "ko"] {
            let messages = catalog(lang);
            assert!(!messages.is_empty());
            assert_eq!(messages.len(), reference.len(), "{lang}");
            check_command(&cmd, lang, &messages);
            for &key in crate::setup_text::MESSAGES {
                assert!(messages.contains_key(key), "{lang} missing setup text for {key:?}");
            }
            for (key, text) in &messages {
                assert!(reference.contains_key(key), "{lang}: {key}");
                assert!(!text.trim().is_empty(), "{lang}: {key}");
                assert_eq!(key.matches("{}").count(), text.matches("{}").count(), "{lang}: {key}");
                assert_eq!(key.matches('\n').count(), text.matches('\n').count(), "{lang}: {key}");
                check_literals(key, text, lang);
            }
        }
    }

    #[test]
    fn interpolation_does_not_parse_or_translate_values() {
        assert_eq!(render("{} / {}", &[&"a{}b", &"こんにちは"]), "a{}b / こんにちは");
        let mut i = 0;
        let text = tr!("{} <test>", { i += 1; i });
        assert_eq!(text, "1 <test>");
        assert_eq!(i, 1);
    }
}
