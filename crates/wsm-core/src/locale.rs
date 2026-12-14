//! Localized CLI labels only. Persisted state, machine output and diagnostic logs stay stable.
use crate::setup_state::SetupStage;
use std::fmt::{Display, Write};
use std::sync::LazyLock;

/// UI callers can translate diagnostics while the daemon and existing callers keep
/// their English output. Data such as paths and device names stays separate.
pub type FormatMessage = fn(&str, &[&dyn Display]) -> String;

/// Substitute each literal "{}" once. Braces in a value never consume other values.
pub fn render(template: &str, values: &[&dyn Display]) -> String {
    debug_assert_eq!(template.matches("{}").count(), values.len(), "{template}");
    let mut out = String::with_capacity(template.len());
    let mut parts = template.split("{}");
    out.push_str(parts.next().unwrap_or_default());
    for value in values {
        let _ = write!(out, "{value}");
        out.push_str(parts.next().unwrap_or_default());
    }
    out
}

pub struct Messages {
    pub language: &'static str,
    stages: [&'static str; SetupStage::ALL.len()],
    pub resume: &'static str,
    pub start: &'static str,
    pub waiting: &'static str,
    pub setup: &'static str,
    pub repair: &'static str,
    pub stopped: &'static str,
    pub last_screen: &'static str,
    pub retry: &'static str,
}

impl Messages {
    pub fn stage(&self, stage: SetupStage) -> &'static str {
        self.stages[stage as usize]
    }
}

pub fn messages() -> &'static Messages {
    static CURRENT: LazyLock<&Messages> = LazyLock::new(|| {
        let locale = ["WSM_LANG", "LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .filter_map(|key| std::env::var(key).ok())
            .find(|v| !v.trim().is_empty())
            .unwrap_or_else(system_locale);
        select(&locale)
    });
    *CURRENT
}

#[cfg(target_os = "windows")]
fn system_locale() -> String {
    let mut buf = [0; 85];
    // Windows includes the terminating null in the count and returns zero on failure.
    let count = unsafe { windows::Win32::Globalization::GetUserDefaultLocaleName(&mut buf) };
    String::from_utf16_lossy(&buf[..(count as usize).saturating_sub(1)])
}

#[cfg(not(target_os = "windows"))]
fn system_locale() -> String {
    String::new()
}

fn select(locale: &str) -> &'static Messages {
    let normalized = locale.trim().to_ascii_lowercase().replace('_', "-");
    let tag = normalized.split(['.', '@']).next().unwrap_or_default();
    match tag.split('-').next().unwrap_or_default() {
        "zh" if matches!(tag, "zh" | "zh-cn" | "zh-sg" | "zh-hans") || tag.starts_with("zh-hans-") => &ZH,
        "hr" => &HR,
        "de" => &DE,
        "es" => &ES,
        "fr" => &FR,
        "it" => &IT,
        "pt" => &PT,
        "pl" => &PL,
        "ru" => &RU,
        "ja" => &JA,
        "ko" => &KO,
        _ => &EN,
    }
}

pub(crate) const EN: Messages = Messages {
    language: "en",
    stages: [
        "Preparing",
        "Downloading macOS Recovery from Apple",
        "Creating the virtual disk",
        "Starting macOS Recovery",
        "Preparing the disk",
        "Starting the macOS installer",
        "Installing macOS",
        "Setting up the macOS account",
        "Waiting for the first sign-in",
        "macOS is ready",
    ],
    resume: "Resuming paused macOS subsystem...",
    start: "Starting macOS subsystem...",
    waiting: "Waiting for macOS to finish booting and sign in...",
    setup: "Setup",
    repair: "Repair",
    stopped: "Stopped",
    last_screen: "Last screen",
    retry: "To continue, run",
};

const ZH: Messages = Messages {
    language: "zh",
    stages: [
        "正在准备",
        "正在从 Apple 下载 macOS 恢复系统",
        "正在创建虚拟磁盘",
        "正在启动 macOS 恢复系统",
        "正在准备磁盘",
        "正在启动 macOS 安装器",
        "正在安装 macOS",
        "正在设置 macOS 账户",
        "正在等待首次登录",
        "macOS 已就绪",
    ],
    resume: "正在恢复 macOS 子系统...",
    start: "正在启动 macOS 子系统...",
    waiting: "正在等待 macOS 完成启动和登录...",
    setup: "设置",
    repair: "修复",
    stopped: "已停止",
    last_screen: "最后的屏幕截图",
    retry: "要继续，请运行",
};

const HR: Messages = Messages {
    language: "hr",
    stages: [
        "Priprema",
        "Preuzimanje oporavka sustava macOS od Applea",
        "Stvaranje virtualnog diska",
        "Pokretanje oporavka sustava macOS",
        "Priprema diska",
        "Pokretanje instalacijskog programa za macOS",
        "Instalacija sustava macOS",
        "Postavljanje računa za macOS",
        "Čekanje prve prijave",
        "macOS je spreman",
    ],
    resume: "Nastavak rada podsustava macOS...",
    start: "Pokretanje podsustava macOS...",
    waiting: "Čekanje pokretanja sustava macOS i prijave...",
    setup: "Postavljanje",
    repair: "Popravak",
    stopped: "Zaustavljeno",
    last_screen: "Posljednja snimka zaslona",
    retry: "Za nastavak pokrenite",
};

const DE: Messages = Messages {
    language: "de",
    stages: [
        "Vorbereitung",
        "macOS-Wiederherstellung wird von Apple geladen",
        "Virtuelle Festplatte wird erstellt",
        "macOS-Wiederherstellung wird gestartet",
        "Festplatte wird vorbereitet",
        "macOS-Installationsprogramm wird gestartet",
        "macOS wird installiert",
        "macOS-Account wird eingerichtet",
        "Warten auf die erste Anmeldung",
        "macOS ist bereit",
    ],
    resume: "macOS-Subsystem wird fortgesetzt...",
    start: "macOS-Subsystem wird gestartet...",
    waiting: "Warten auf Systemstart und Anmeldung bei macOS...",
    setup: "Einrichtung",
    repair: "Reparatur",
    stopped: "Angehalten",
    last_screen: "Letzter Bildschirm",
    retry: "Zum Fortfahren ausführen",
};

const ES: Messages = Messages {
    language: "es",
    stages: [
        "Preparando",
        "Descargando Recuperación de macOS de Apple",
        "Creando el disco virtual",
        "Iniciando Recuperación de macOS",
        "Preparando el disco",
        "Iniciando el instalador de macOS",
        "Instalando macOS",
        "Configurando la cuenta de macOS",
        "Esperando el primer inicio de sesión",
        "macOS está listo",
    ],
    resume: "Reanudando el subsistema de macOS...",
    start: "Iniciando el subsistema de macOS...",
    waiting: "Esperando el arranque y el inicio de sesión de macOS...",
    setup: "Configuración",
    repair: "Reparación",
    stopped: "Detenido",
    last_screen: "Última captura",
    retry: "Para continuar, ejecuta",
};

const FR: Messages = Messages {
    language: "fr",
    stages: [
        "Préparation",
        "Téléchargement de Récupération macOS depuis Apple",
        "Création du disque virtuel",
        "Démarrage de Récupération macOS",
        "Préparation du disque",
        "Démarrage du programme d’installation de macOS",
        "Installation de macOS",
        "Configuration du compte macOS",
        "En attente de la première connexion",
        "macOS est prêt",
    ],
    resume: "Reprise du sous-système macOS...",
    start: "Démarrage du sous-système macOS...",
    waiting: "En attente du démarrage de macOS et de l’ouverture de session...",
    setup: "Configuration",
    repair: "Réparation",
    stopped: "Arrêt",
    last_screen: "Dernière capture",
    retry: "Pour continuer, exécutez",
};

const IT: Messages = Messages {
    language: "it",
    stages: [
        "Preparazione",
        "Download di macOS Recovery da Apple",
        "Creazione del disco virtuale",
        "Avvio di macOS Recovery",
        "Preparazione del disco",
        "Avvio del programma di installazione di macOS",
        "Installazione di macOS",
        "Configurazione dell’account macOS",
        "In attesa del primo accesso",
        "macOS è pronto",
    ],
    resume: "Ripresa del sottosistema macOS...",
    start: "Avvio del sottosistema macOS...",
    waiting: "In attesa dell’avvio di macOS e dell’accesso...",
    setup: "Configurazione",
    repair: "Riparazione",
    stopped: "Interrotto",
    last_screen: "Ultima schermata",
    retry: "Per continuare, esegui",
};

const PT: Messages = Messages {
    language: "pt",
    stages: [
        "Preparando",
        "Baixando a Recuperação do macOS da Apple",
        "Criando o disco virtual",
        "Iniciando a Recuperação do macOS",
        "Preparando o disco",
        "Iniciando o instalador do macOS",
        "Instalando o macOS",
        "Configurando a conta do macOS",
        "Aguardando o primeiro início de sessão",
        "O macOS está pronto",
    ],
    resume: "Retomando o subsistema do macOS...",
    start: "Iniciando o subsistema do macOS...",
    waiting: "Aguardando a inicialização do macOS e o início de sessão...",
    setup: "Configuração",
    repair: "Reparo",
    stopped: "Interrompido",
    last_screen: "Última captura de tela",
    retry: "Para continuar, execute",
};

const PL: Messages = Messages {
    language: "pl",
    stages: [
        "Przygotowywanie",
        "Pobieranie systemu odzyskiwania macOS od Apple",
        "Tworzenie dysku wirtualnego",
        "Uruchamianie systemu odzyskiwania macOS",
        "Przygotowywanie dysku",
        "Uruchamianie instalatora macOS",
        "Instalowanie macOS",
        "Konfigurowanie konta macOS",
        "Oczekiwanie na pierwsze logowanie",
        "System macOS jest gotowy",
    ],
    resume: "Wznawianie podsystemu macOS...",
    start: "Uruchamianie podsystemu macOS...",
    waiting: "Oczekiwanie na uruchomienie macOS i zalogowanie...",
    setup: "Konfiguracja",
    repair: "Naprawa",
    stopped: "Zatrzymano",
    last_screen: "Ostatni zrzut ekranu",
    retry: "Aby kontynuować, uruchom",
};

const RU: Messages = Messages {
    language: "ru",
    stages: [
        "Подготовка",
        "Загрузка системы восстановления macOS с серверов Apple",
        "Создание виртуального диска",
        "Запуск системы восстановления macOS",
        "Подготовка диска",
        "Запуск установщика macOS",
        "Установка macOS",
        "Настройка учётной записи macOS",
        "Ожидание первого входа",
        "macOS готова к работе",
    ],
    resume: "Возобновление работы подсистемы macOS...",
    start: "Запуск подсистемы macOS...",
    waiting: "Ожидание загрузки macOS и входа в систему...",
    setup: "Настройка",
    repair: "Восстановление",
    stopped: "Остановлено",
    last_screen: "Последний снимок экрана",
    retry: "Чтобы продолжить, выполните",
};

const JA: Messages = Messages {
    language: "ja",
    stages: [
        "準備中",
        "Apple から macOS 復旧をダウンロード中",
        "仮想ディスクを作成中",
        "macOS 復旧を起動中",
        "ディスクを準備中",
        "macOS インストーラを起動中",
        "macOS をインストール中",
        "macOS アカウントを設定中",
        "初回ログインを待機中",
        "macOS の準備ができました",
    ],
    resume: "macOS サブシステムを再開しています...",
    start: "macOS サブシステムを起動しています...",
    waiting: "macOS の起動とログインを待っています...",
    setup: "設定",
    repair: "修復",
    stopped: "停止",
    last_screen: "最後の画面",
    retry: "続行するには次のコマンドを実行してください",
};

const KO: Messages = Messages {
    language: "ko",
    stages: [
        "준비 중",
        "Apple에서 macOS 복구 시스템 다운로드 중",
        "가상 디스크 생성 중",
        "macOS 복구 시스템 시작 중",
        "디스크 준비 중",
        "macOS 설치 프로그램 시작 중",
        "macOS 설치 중",
        "macOS 계정 설정 중",
        "첫 로그인 대기 중",
        "macOS가 준비되었습니다",
    ],
    resume: "macOS 하위 시스템을 다시 시작하는 중...",
    start: "macOS 하위 시스템 시작 중...",
    waiting: "macOS 부팅 및 로그인 대기 중...",
    setup: "설정",
    repair: "복구",
    stopped: "중지됨",
    last_screen: "마지막 화면",
    retry: "계속하려면 다음 명령을 실행하세요",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_language_from_platform_tags() {
        assert_eq!(select("zh_Hans_CN.UTF-8").setup, "设置");
        assert_eq!(select("pt_BR.UTF-8").setup, "Configuração");
        assert_eq!(select("DE-de").stage(SetupStage::Ready), "macOS ist bereit");
        for lang in ["C", "POSIX", "zh-Hant-TW", "unknown", ""] {
            assert_eq!(select(lang).setup, EN.setup);
        }
    }

    #[test]
    fn each_catalog_covers_every_stage_in_order() {
        for tag in ["en", "zh-CN", "hr", "de", "es", "fr", "it", "pt-BR", "pl", "ru", "ja", "ko"] {
            let m = select(tag);
            for (i, stage) in SetupStage::ALL.into_iter().enumerate() {
                assert_eq!(i, stage as usize);
                assert!(!m.stage(stage).is_empty());
            }
            if tag != "en" {
                assert_ne!(m.waiting, EN.waiting);
            }
        }
    }
}
