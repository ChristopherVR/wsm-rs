//! Localize Clap's display text while keeping its parser, command names and exit codes.
use std::ffi::OsString;
use std::io::{self, Write};

use clap::error::{ContextKind as Context, ErrorKind};
use clap::{Command, CommandFactory, Error, Parser};

use crate::{Cli, i18n};

pub(crate) fn parse_from(args: Vec<OsString>) -> Cli {
    let error = match Cli::try_parse_from(&args) {
        Ok(cli) => return cli,
        Err(error) => error,
    };
    let Some(words) = Words::for_language(i18n::language()) else {
        error.exit()
    };
    let text = match error.kind() {
        ErrorKind::DisplayHelp | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
            // Build a translated command tree only for help. In particular, a guest
            // program receiving --help via `wsm exec` never reaches this branch.
            let cmd = translated_command(Cli::command(), i18n::translate);
            match cmd.try_get_matches_from(args) {
                Err(help) if help.kind() == error.kind() => words.help(&help.to_string()),
                _ => error.exit(),
            }
        }
        // Keep the machine-readable version string and unexpected internal errors intact.
        ErrorKind::DisplayVersion | ErrorKind::Io | ErrorKind::Format => error.exit(),
        _ => words.error(&error),
    };
    if error.use_stderr() {
        let _ = io::stderr().lock().write_all(text.as_bytes());
    } else {
        let _ = io::stdout().lock().write_all(text.as_bytes());
    }
    std::process::exit(error.exit_code())
}

fn translated_command(mut cmd: Command, translate: fn(&str) -> &str) -> Command {
    if let Some(text) = cmd.get_about() {
        let about = translate(&text.to_string()).to_owned();
        cmd = cmd.about(about);
    }
    if let Some(text) = cmd.get_long_about() {
        let about = translate(&text.to_string()).to_owned();
        cmd = cmd.long_about(about);
    }
    cmd.mut_args(|mut arg| {
        if let Some(text) = arg.get_help() {
            let help = translate(&text.to_string()).to_owned();
            arg = arg.help(help);
        }
        if let Some(text) = arg.get_long_help() {
            let help = translate(&text.to_string()).to_owned();
            arg = arg.long_help(help);
        }
        arg
    })
    .mut_subcommands(|sub| translated_command(sub, translate))
}

const LANGUAGES: [&str; 11] = [
    "zh", "hr", "de", "es", "fr", "it", "pt", "pl", "ru", "ja", "ko",
];

#[derive(Clone, Copy)]
struct Words(usize);

impl Words {
    fn for_language(lang: &str) -> Option<Self> {
        LANGUAGES.iter().position(|&name| name == lang).map(Self)
    }

    // Clap generates these headings and annotations after the command tree is built.
    // Only change labels, never option names, command tokens, defaults or user input.
    fn help(self, text: &str) -> String {
        let mut result = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            let mut line = line.to_owned();
            for heading in ["Usage", "Commands", "Options", "Arguments"] {
                if line.starts_with(&format!("{heading}:")) {
                    line.replace_range(..heading.len(), self.word(heading));
                    break;
                }
            }
            for label in ["default", "possible values", "aliases", "env"] {
                let prefix = format!("[{label}: ");
                if let Some(start) = line.find(&prefix) {
                    line.replace_range(start + 1..start + 1 + label.len(), self.word(label));
                }
            }
            for label in [
                "Print this message or the help of the given subcommand(s)",
                "Print help for the subcommand(s)",
                "Print help (see more with '--help')",
                "Print help (see a summary with '-h')",
                "Print help",
                "Print version",
                "Possible values:",
            ] {
                let end = line.trim_end().len();
                if line[..end].ends_with(label) {
                    line.replace_range(end - label.len()..end, self.word(label));
                    break;
                }
            }
            result.push_str(&line);
        }
        result
    }

    fn error(self, error: &Error) -> String {
        // Use structured context so user-provided values never undergo translation.
        let get = |key| error.get(key).map(ToString::to_string).unwrap_or_default();
        let arg = get(Context::InvalidArg);
        let prior = get(Context::PriorArg);
        let value = get(Context::InvalidValue);
        let title = match error.kind() {
            ErrorKind::UnknownArgument => "Unknown argument",
            ErrorKind::InvalidSubcommand => "Unknown command",
            ErrorKind::MissingSubcommand => "Missing command",
            ErrorKind::MissingRequiredArgument => "Missing required arguments",
            ErrorKind::InvalidValue if value.is_empty() => "Missing value",
            ErrorKind::ArgumentConflict if !arg.is_empty() && arg == prior => "Repeated argument",
            ErrorKind::ArgumentConflict => "Conflicting arguments",
            ErrorKind::NoEquals => "Expected =",
            ErrorKind::TooManyValues | ErrorKind::TooFewValues | ErrorKind::WrongNumberOfValues => {
                "Wrong number of values"
            }
            ErrorKind::InvalidUtf8 => "Invalid UTF-8",
            _ => "Invalid value",
        };
        let mut result = format!("{}: {}", self.word("Error"), self.word(title));
        let command = get(Context::InvalidSubcommand);
        let other = if prior == arg { "" } else { &prior };
        for item in [arg.as_str(), &command, other, &value] {
            if !item.is_empty() {
                result.push_str(&format!(" '{item}'"));
            }
        }
        result.push('\n');
        for (label, key) in [
            ("possible values", Context::ValidValue),
            ("Commands", Context::ValidSubcommand),
            ("Expected", Context::ExpectedNumValues),
            ("Minimum", Context::MinValues),
            ("Received", Context::ActualNumValues),
            ("Suggestion", Context::SuggestedArg),
            ("Suggestion", Context::SuggestedValue),
            ("Suggestion", Context::SuggestedSubcommand),
        ] {
            if let Some(item) = error.get(key) {
                result.push_str(&format!("  {}: {item}\n", self.word(label)));
            }
        }
        if let Some(usage) = error.get(Context::Usage) {
            result.push_str(&format!("\n{}\n", self.help(&usage.to_string())));
        }
        result.push_str(&format!("\n{}\n", self.word("See --help")));
        result
    }

    #[rustfmt::skip]
    fn word(self, key: &'static str) -> &'static str {
        let row: [&str; LANGUAGES.len()] = match key {
            "Usage" => ["用法", "Upotreba", "Aufruf", "Uso", "Utilisation", "Uso", "Uso", "Użycie", "Использование", "使い方", "사용법"],
            "Commands" => ["命令", "Naredbe", "Befehle", "Comandos", "Commandes", "Comandi", "Comandos", "Polecenia", "Команды", "コマンド", "명령"],
            "Options" => ["选项", "Mogućnosti", "Optionen", "Opciones", "Options", "Opzioni", "Opções", "Opcje", "Параметры", "オプション", "옵션"],
            "Arguments" => ["参数", "Argumenti", "Argumente", "Argumentos", "Arguments", "Argomenti", "Argumentos", "Argumenty", "Аргументы", "引数", "인수"],
            "default" => ["默认值", "zadano", "Standard", "predeterminado", "par défaut", "predefinito", "padrão", "domyślnie", "по умолчанию", "既定値", "기본값"],
            "possible values" => ["可选值", "moguće vrijednosti", "mögliche Werte", "valores posibles", "valeurs possibles", "valori possibili", "valores possíveis", "możliwe wartości", "допустимые значения", "指定可能な値", "가능한 값"],
            "aliases" => ["别名", "drugi nazivi", "Aliasse", "alias", "alias", "alias", "apelidos", "aliasy", "псевдонимы", "別名", "별칭"],
            "env" => ["环境变量", "varijabla okruženja", "Umgebungsvariable", "variable de entorno", "variable d’environnement", "variabile d’ambiente", "variável de ambiente", "zmienna środowiskowa", "переменная окружения", "環境変数", "환경 변수"],
            "Print this message or the help of the given subcommand(s)" => ["显示本帮助或指定子命令的帮助", "Prikaži ovu poruku ili pomoć za odabranu podnaredbu", "Diese Hilfe oder die Hilfe zu einem Unterbefehl anzeigen", "Mostrar esta ayuda o la de un subcomando", "Afficher cette aide ou celle d’une sous-commande", "Mostra questa guida o quella di un sottocomando", "Mostrar esta ajuda ou a de um subcomando", "Wyświetl tę pomoc lub pomoc dla podpolecenia", "Показать эту справку или справку по подкоманде", "このヘルプまたは指定したサブコマンドのヘルプを表示", "이 도움말 또는 지정된 하위 명령의 도움말 표시"],
            "Print help for the subcommand(s)" => ["显示子命令帮助", "Prikaži pomoć za podnaredbe", "Hilfe zu Unterbefehlen anzeigen", "Mostrar ayuda de los subcomandos", "Afficher l’aide des sous-commandes", "Mostra la guida dei sottocomandi", "Mostrar a ajuda dos subcomandos", "Wyświetl pomoc dla podpoleceń", "Показать справку по подкомандам", "サブコマンドのヘルプを表示", "하위 명령 도움말 표시"],
            "Print help (see more with '--help')" => ["显示帮助（详情见 --help）", "Prikaži pomoć (više uz --help)", "Hilfe anzeigen (Details mit --help)", "Mostrar ayuda (detalles con --help)", "Afficher l’aide (détails avec --help)", "Mostra la guida (dettagli con --help)", "Mostrar ajuda (detalhes com --help)", "Wyświetl pomoc (szczegóły w --help)", "Показать справку (подробнее в --help)", "ヘルプを表示（詳細は --help）", "도움말 표시 (자세히 보려면 --help)"],
            "Print help (see a summary with '-h')" => ["显示帮助（摘要见 -h）", "Prikaži pomoć (sažetak uz -h)", "Hilfe anzeigen (Kurzfassung mit -h)", "Mostrar ayuda (resumen con -h)", "Afficher l’aide (résumé avec -h)", "Mostra la guida (riepilogo con -h)", "Mostrar ajuda (resumo com -h)", "Wyświetl pomoc (skrót w -h)", "Показать справку (кратко в -h)", "ヘルプを表示（概要は -h）", "도움말 표시 (요약은 -h)"],
            "Print help" => ["显示帮助", "Prikaži pomoć", "Hilfe anzeigen", "Mostrar ayuda", "Afficher l’aide", "Mostra la guida", "Mostrar ajuda", "Wyświetl pomoc", "Показать справку", "ヘルプを表示", "도움말 표시"],
            "Print version" => ["显示版本", "Prikaži verziju", "Version anzeigen", "Mostrar versión", "Afficher la version", "Mostra la versione", "Mostrar versão", "Wyświetl wersję", "Показать версию", "バージョンを表示", "버전 표시"],
            "Possible values:" => ["可选值：", "Moguće vrijednosti:", "Mögliche Werte:", "Valores posibles:", "Valeurs possibles :", "Valori possibili:", "Valores possíveis:", "Możliwe wartości:", "Допустимые значения:", "指定可能な値：", "가능한 값:"],
            "Error" => ["错误", "Pogreška", "Fehler", "Error", "Erreur", "Errore", "Erro", "Błąd", "Ошибка", "エラー", "오류"],
            "Unknown argument" => ["未知参数", "Nepoznat argument", "Unbekanntes Argument", "Argumento desconocido", "Argument inconnu", "Argomento sconosciuto", "Argumento desconhecido", "Nieznany argument", "Неизвестный аргумент", "不明な引数", "알 수 없는 인수"],
            "Unknown command" => ["未知命令", "Nepoznata naredba", "Unbekannter Befehl", "Comando desconocido", "Commande inconnue", "Comando sconosciuto", "Comando desconhecido", "Nieznane polecenie", "Неизвестная команда", "不明なコマンド", "알 수 없는 명령"],
            "Missing command" => ["缺少子命令", "Nedostaje podnaredba", "Unterbefehl fehlt", "Falta un subcomando", "Sous-commande manquante", "Sottocomando mancante", "Falta um subcomando", "Brak podpolecenia", "Отсутствует подкоманда", "サブコマンドが必要です", "하위 명령 필요"],
            "Missing required arguments" => ["缺少必需参数", "Nedostaju obvezni argumenti", "Erforderliche Argumente fehlen", "Faltan argumentos obligatorios", "Arguments obligatoires manquants", "Argomenti obbligatori mancanti", "Faltam argumentos obrigatórios", "Brak wymaganych argumentów", "Отсутствуют обязательные аргументы", "必須の引数がありません", "필수 인수 누락"],
            "Missing value" => ["缺少参数值", "Nedostaje vrijednost", "Wert fehlt", "Falta un valor", "Valeur manquante", "Valore mancante", "Falta um valor", "Brak wartości", "Отсутствует значение", "値が必要です", "값 누락"],
            "Repeated argument" => ["参数重复", "Ponovljeni argument", "Doppeltes Argument", "Argumento repetido", "Argument répété", "Argomento ripetuto", "Argumento repetido", "Powtórzony argument", "Повторяющийся аргумент", "引数が重複しています", "중복된 인수"],
            "Conflicting arguments" => ["参数冲突", "Nespojivi argumenti", "Unvereinbare Argumente", "Argumentos incompatibles", "Arguments incompatibles", "Argomenti incompatibili", "Argumentos incompatíveis", "Sprzeczne argumenty", "Несовместимые аргументы", "引数の組み合わせが無効です", "함께 사용할 수 없는 인수"],
            "Expected =" => ["需要等号 =", "Očekuje se =", "Gleichheitszeichen erwartet (=)", "Se esperaba =", "Signe = attendu", "Manca il segno =", "Esperava-se =", "Oczekiwano znaku =", "Ожидается знак =", "= が必要です", "등호(=) 필요"],
            "Wrong number of values" => ["值的数量不正确", "Pogrešan broj vrijednosti", "Falsche Anzahl an Werten", "Cantidad de valores incorrecta", "Nombre incorrect de valeurs", "Numero di valori errato", "Número de valores incorreto", "Nieprawidłowa liczba wartości", "Неверное число значений", "値の数が正しくありません", "값 개수 오류"],
            "Invalid UTF-8" => ["无效的 UTF-8 编码", "Neispravan UTF-8", "Ungültige UTF-8-Kodierung", "UTF-8 no válido", "Encodage UTF-8 incorrect", "UTF-8 non valido", "UTF-8 inválido", "Nieprawidłowe kodowanie UTF-8", "Неверная кодировка UTF-8", "UTF-8 が無効です", "잘못된 UTF-8"],
            "Invalid value" => ["无效的值", "Neispravna vrijednost", "Ungültiger Wert", "Valor no válido", "Valeur incorrecte", "Valore non valido", "Valor inválido", "Nieprawidłowa wartość", "Недопустимое значение", "無効な値", "잘못된 값"],
            "Expected" => ["预期数量", "Očekivano", "Erwartet", "Se esperaban", "Attendu", "Previsti", "Esperado", "Oczekiwano", "Ожидалось", "必要な数", "예상 개수"],
            "Minimum" => ["最少", "Najmanje", "Mindestens", "Mínimo", "Minimum", "Minimo", "Mínimo", "Minimum", "Минимум", "最小数", "최소"],
            "Received" => ["实际数量", "Primljeno", "Erhalten", "Recibidos", "Reçu", "Ricevuti", "Recebido", "Podano", "Получено", "実際の数", "입력 개수"],
            "Suggestion" => ["建议", "Prijedlog", "Vorschlag", "Sugerencia", "Suggestion", "Suggerimento", "Sugestão", "Sugestia", "Возможный вариант", "候補", "추천"],
            "See --help" => ["运行 --help 查看详情。", "Više informacija potražite uz --help.", "Weitere Informationen mit --help.", "Usa --help para obtener más información.", "Consultez --help pour plus d’informations.", "Per maggiori informazioni, usa --help.", "Use --help para mais informações.", "Więcej informacji uzyskasz za pomocą --help.", "Подробности см. в --help.", "詳しくは --help を参照してください。", "자세한 내용은 --help를 참조하세요."],
            _ => return key,
        };
        row[self.0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{Arg, ArgAction};

    #[test]
    fn descriptions_reach_nested_commands_and_both_help_formats() {
        fn translate(s: &str) -> &str {
            match s {
                "About" => "Überblick",
                "Long about" => "Ausführliche Beschreibung",
                "Help" => "Kurzhilfe",
                "Long help" => "Ausführliche Hilfe",
                _ => s,
            }
        }
        let cmd = Command::new("wsm").subcommand(
            Command::new("one").subcommand(
                Command::new("two")
                    .about("About")
                    .long_about("Long about")
                    .arg(
                        Arg::new("flag")
                            .long("flag")
                            .action(ArgAction::SetTrue)
                            .help("Help")
                            .long_help("Long help"),
                    ),
            ),
        );
        let cmd = translated_command(cmd, translate);
        for (flag, title, detail) in [
            ("--help", "Ausführliche Beschreibung", "Ausführliche Hilfe"),
            ("-h", "Überblick", "Kurzhilfe"),
        ] {
            let error = cmd
                .clone()
                .try_get_matches_from(["wsm", "one", "two", flag])
                .unwrap_err();
            assert_eq!(error.exit_code(), 0);
            let help = Words::for_language("de").unwrap().help(&error.to_string());
            for expected in ["Aufruf: wsm one two", "Optionen:", "--flag", title, detail] {
                assert!(help.contains(expected), "{help}");
            }
        }
    }

    #[test]
    fn localized_headings_and_generated_help_keep_flags_and_defaults() {
        assert!(Words::for_language("en").is_none());
        let main = Cli::try_parse_from(["wsm", "--help"])
            .unwrap_err()
            .to_string();
        let safari = Cli::try_parse_from(["wsm", "safari", "--help"])
            .unwrap_err()
            .to_string();
        for lang in LANGUAGES {
            let words = Words::for_language(lang).unwrap();
            let help = words.help(&main);
            for label in ["Usage", "Commands", "Options", "Print version"] {
                assert!(help.contains(words.word(label)), "{lang} {label}");
            }
            assert!(!help.contains("Print this message"));
            let help = words.help(&safari);
            for expected in [
                "--webdriver",
                "--help",
                "https://webkit.org",
                words.word("Arguments"),
                words.word("default"),
            ] {
                assert!(help.contains(expected), "{lang} {expected}");
            }
        }
    }

    #[test]
    fn invalid_input_keeps_the_actual_token_and_suggestions() {
        let words = Words::for_language("fr").unwrap();
        let error = Cli::try_parse_from(["wsm", "safari", "--webdirver"]).unwrap_err();
        assert_eq!(error.exit_code(), 2);
        let rendered = words.error(&error);
        for label in [
            "Argument inconnu",
            "--webdirver",
            "--webdriver",
            "Utilisation:",
            "--help",
        ] {
            assert!(rendered.contains(label), "{rendered}");
        }
        let error =
            Cli::try_parse_from(["wsm", "macos27", "boot-image", "Print help"]).unwrap_err();
        let rendered = words.error(&error);
        for label in ["Valeur incorrecte", "Print help", "system", "recovery"] {
            assert!(rendered.contains(label), "{rendered}");
        }
    }

    #[test]
    fn guest_program_help_is_passed_through() {
        let args = ["wsm", "exec", "--", "example", "--help"]
            .map(OsString::from)
            .to_vec();
        let cli = parse_from(args);
        let crate::Commands::Exec { command, args, .. } = cli.command else {
            panic!("guest command was intercepted");
        };
        assert_eq!(command, "example");
        assert_eq!(args, ["--help"]);
    }
}
