//! Localize Orchard UI text before interpolating values. Commands, child output and
//! structured protocols never pass through the translation catalog.
use std::collections::HashMap;
use std::fmt::{Display, Write};
use std::sync::LazyLock;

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

/// Only the literal "{}" is special. A path containing braces or any user-supplied
/// text is written exactly once and cannot consume another argument.
fn render(template: &str, values: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut parts = template.split("{}");
    out.push_str(parts.next().unwrap_or_default());
    for value in values {
        let _ = write!(out, "{value}");
        out.push_str(parts.next().unwrap_or_default());
    }
    out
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

    #[test]
    fn all_catalogs_cover_the_cli_and_preserve_parameters() {
        let reference = catalog("de");
        let cmd = crate::Cli::command();
        for lang in ["zh", "hr", "de", "es", "fr", "it", "pt", "pl", "ru", "ja", "ko"] {
            let messages = catalog(lang);
            assert!(!messages.is_empty());
            assert_eq!(messages.len(), reference.len(), "{lang}");
            check_command(&cmd, lang, &messages);
            for (key, text) in &messages {
                assert!(reference.contains_key(key), "{lang}: {key}");
                assert!(!text.trim().is_empty(), "{lang}: {key}");
                assert_eq!(key.matches("{}").count(), text.matches("{}").count(), "{lang}: {key}");
                for literal in key.split('`').skip(1).step_by(2) {
                    assert!(text.contains(literal), "{lang}: {literal} missing from {text}");
                }
                for suffix in key.split("--").skip(1) {
                    let name = suffix.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                        .next().unwrap_or_default();
                    if name.starts_with(|c: char| c.is_ascii_alphabetic()) {
                        assert!(text.contains(&format!("--{name}")), "{lang}: --{name} missing from {text}");
                    }
                }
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
