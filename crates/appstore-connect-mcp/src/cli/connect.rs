//! `appstore-connect-mcp connect` — подключение сервера к MCP-клиенту одной командой.
//!
//! Сценарий: ключ профиля (сохранённый рабочий ключ используется как есть; иначе —
//! страница ключей App Store Connect с подсказкой, путь к `.p8`, Key ID, Issuer ID,
//! проверка `GET /v1/apps?limit=1`, ключ в системное хранилище) → данные учётной записи в
//! `profiles.toml` → запись сервера в конфигурацию клиента после подтверждения → в конце,
//! один раз, предложение удалить исходный файл ключа.
//!
//! Настройки сервера (права, наборы, пределы) `connect` не меняет и одобрения не просит: у
//! нового профиля они по умолчанию ([`ProfileSettings::new_profile`]), дальше их меняет
//! только `ui`.
//!
//! Ключ не проходит через агента и не попадает ни в аргументы, ни в конфигурацию клиента:
//! клиент получает только команду `appstore-connect-mcp serve --profile <профиль>`.

use std::path::PathBuf;

use anyhow::{Context, bail};
use appstore_connect_api::ApiKey;
use appstore_connect_api::auth::{AuthError, KeyStore, KeyringStore};
use clap::Args;
use mcp_kit::registrations::ConfigPaths;

use super::ProfileArg;
use crate::clients::claude::{self, CommandRunner, SystemRunner};
use crate::clients::{
    ClientKind, EXE_STEM, Scope, ServerSpec, codex, default_server_name, long_name_warning,
};
use crate::login::{
    Guide, KeyInput, NewKey, offer_to_delete_key_file, offer_vendor_number, remember_key,
    resolve_issuer, resolve_stored_key_id, store_new_key,
};
use crate::profiles::{
    ProfileRepo, ProfileSettings, validate_profile_name, validate_vendor_number,
};
use crate::ui::{SilentUi, TerminalUi, Ui};
use crate::verify::{ApiVerifier, KeyVerifier};

pub use crate::login::API_KEYS_URL;

const CONNECT_HELP: &str = "\
The server reads the API key from the system keychain by profile name. If the profile has no \
stored key yet, connect walks you through getting one step by step: what the key file, the Key \
ID and the Issuer ID are, how to create a team key (the App Store Connect API keys page opens \
in your browser), where to find the downloaded AuthKey_<KEYID>.p8 and the Issuer ID, and, \
optionally, the vendor number for reports. The key is \
checked with GET /v1/apps?limit=1 and stored only in the keychain. If the profile already has \
a working key, it is reused: re-running connect only registers the server again. Pass \
--key-file to replace the stored key.

The client config gets only the command `appstore-connect-mcp serve --profile <profile>`; \
never the key. A new profile is read-only, and the agent enables toolsets on demand. connect \
does not change the settings of an existing profile: change the access, the toolsets and the \
other settings in `appstore-connect-mcp ui`.

One profile is one App Store Connect account. The server name in the client is \
appstore-connect for the default profile and asc-<profile> for others, so that tool names \
mcp__<server>__<tool> stay within the 64-character limit of clients.

An entry with the same name that runs this profile is updated after confirmation (or with \
--yes). An entry that runs another profile or another server changes only after an explicit \
answer in the terminal, never with --yes. In Codex, an entry that runs appstore-connect-mcp \
gets only a new command and arguments and keeps its other fields; another server is replaced \
completely. In Claude Code, the entry is removed and added again: if an entry that runs \
appstore-connect-mcp would lose its environment variables, connect changes nothing, exits with \
an error and says what to do. If the entry already runs this command, it stays as is.

With --no-input (alias --silent) nothing is asked and no browser is opened: a new key needs \
--key-file and --issuer-id or --individual (unless saved in the profile), and changing the \
client config needs --yes.

Links open in the default browser; over SSH, without a graphical session or with --no-browser \
they are only printed.";

#[derive(Debug, Clone, Args)]
#[command(after_help = CONNECT_HELP)]
pub struct ConnectArgs {
    /// MCP client to register the server in.
    #[arg(value_enum)]
    pub client: ClientKind,
    #[command(flatten)]
    pub profile: ProfileArg,
    /// MCP server name in the client config. Default: appstore-connect for the default
    /// profile, asc-<profile> for others.
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,
    /// Where to register the server in the client. Codex supports only `user`.
    #[arg(long, value_enum, default_value_t = Scope::User)]
    pub scope: Scope,
    /// Path to the API key file downloaded from App Store Connect (AuthKey_<KEYID>.p8).
    /// Replaces the stored key of the profile.
    #[arg(long, value_name = "PATH")]
    pub key_file: Option<PathBuf>,
    /// Key ID of the key. Default: the KEYID part of the file name AuthKey_<KEYID>.p8, or
    /// the one saved in the profile.
    #[arg(long, value_name = "ID")]
    pub key_id: Option<String>,
    /// Issuer ID of a team key (Users and Access > Integrations > App Store Connect API).
    /// Default: the one saved in the profile.
    #[arg(long, value_name = "UUID", conflicts_with = "individual")]
    pub issuer_id: Option<String>,
    /// The key is an individual key (no Issuer ID).
    #[arg(long)]
    pub individual: bool,
    /// Vendor number for sales and finance reports (Payments and Financial Reports).
    #[arg(long, value_name = "NUMBER")]
    pub vendor_number: Option<String>,
    /// Do not ask for confirmation before changing the client config.
    ///
    /// An entry with the same name that runs another server or another profile is never
    /// changed with --yes.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Do not check the key against the App Store Connect API.
    #[arg(long)]
    pub no_verify: bool,
    /// Do not open links in a browser; only print them.
    #[arg(long)]
    pub no_browser: bool,
    /// Do not ask anything and do not open a browser: take every value from flags and the
    /// profile. Requires --yes.
    #[arg(long, visible_alias = "silent")]
    pub no_input: bool,
}

impl ConnectArgs {
    fn key_input(&self) -> KeyInput<'_> {
        KeyInput {
            key_file: self.key_file.as_deref(),
            key_id: self.key_id.as_deref(),
            issuer_id: self.issuer_id.as_deref(),
            individual: self.individual,
        }
    }
}

pub async fn run(args: ConnectArgs) -> anyhow::Result<()> {
    let exe = mcp_kit::exe::registration_path()
        .context("cannot determine the path of appstore-connect-mcp")?;
    let codex_home = match args.client {
        ClientKind::Codex => codex::default_codex_home()?,
        ClientKind::ClaudeCode => PathBuf::new(),
    };
    let verifier = (!args.no_verify).then(ApiVerifier::new).transpose()?;
    let mut env = ConnectEnv {
        store: &KeyringStore,
        repo: &ProfileRepo::open_default()?,
        verifier: verifier.as_ref(),
        runner: &mut SystemRunner,
        ui: &mut TerminalUi,
        exe,
        codex_home,
        paths: ConfigPaths::discover(std::env::current_dir().ok().as_deref()),
        guide: Guide::detect(args.no_browser),
    };
    connect(&mut env, &args).await
}

/// Зависимости `connect`; в тестах подменяются хранилищем в памяти и временными каталогами.
pub struct ConnectEnv<'a, V> {
    pub store: &'a dyn KeyStore,
    pub repo: &'a ProfileRepo,
    /// Проверка ключа; `None` — `--no-verify`.
    pub verifier: Option<&'a V>,
    pub runner: &'a mut dyn CommandRunner,
    pub ui: &'a mut dyn Ui,
    pub exe: PathBuf,
    pub codex_home: PathBuf,
    /// Где искать прежнюю запись Claude Code.
    pub paths: ConfigPaths,
    /// Браузер и каталог загрузок для пошагового мастера (решается в `run`).
    pub guide: Guide,
}

pub async fn connect<V: KeyVerifier>(
    env: &mut ConnectEnv<'_, V>,
    args: &ConnectArgs,
) -> anyhow::Result<()> {
    let client = args.client;
    let profile = args.profile.profile.as_str();
    validate_profile_name(profile)?;

    // Всё, что можно проверить без вопросов, — до первого вопроса пользователю.
    let input = args.key_input();
    input.validate()?;
    let vendor_number = args
        .vendor_number
        .as_deref()
        .map(validate_vendor_number)
        .transpose()?;
    if args.no_input && !args.yes {
        bail!("--no-input cannot ask for confirmation; add --yes to change the client config");
    }
    let name = args
        .name
        .clone()
        .unwrap_or_else(|| default_server_name(profile));
    let spec = ServerSpec::new(&name, &env.exe, profile)?;
    let mut settings = env
        .repo
        .get(profile)?
        .unwrap_or_else(ProfileSettings::new_profile);
    let up_to_date = match client {
        ClientKind::ClaudeCode => claude::is_up_to_date(&env.paths, args.scope, &spec)?,
        ClientKind::Codex => {
            codex::ensure_scope(args.scope)?;
            false
        }
    };
    if client == ClientKind::ClaudeCode && !up_to_date {
        claude::ensure_available(env.runner)?;
    }
    if let Some(warning) = long_name_warning(&name) {
        env.ui.say(&warning);
    }

    // Тихий режим: тот же сценарий, но без вопросов, браузера и пояснений.
    let mut silent;
    let ui: &mut dyn Ui = if args.no_input {
        env.guide = Guide::none();
        silent = SilentUi::new(&mut *env.ui);
        &mut silent
    } else {
        &mut *env.ui
    };
    let new_key = profile_key(
        env.store,
        env.verifier,
        ui,
        &env.guide,
        &input,
        profile,
        &mut settings,
    )
    .await?;

    if vendor_number.is_some() {
        settings.vendor_number = vendor_number;
    } else if new_key.as_ref().is_some_and(|key| key.guided) {
        offer_vendor_number(ui, &env.guide, &mut settings);
    }
    settings.client = Some(client.name().to_owned());
    env.repo.upsert(profile, settings)?;
    ui.say(&format!(
        "Profile `{profile}` saved to {}.",
        env.repo.path().display()
    ));

    if up_to_date {
        ui.say(&format!(
            "Claude Code ({} scope) already runs `{}` as MCP server `{}`; its config was not \
             changed.",
            args.scope.as_str(),
            spec.display(),
            spec.name
        ));
    } else {
        let registered = match client {
            ClientKind::ClaudeCode => {
                claude::register(env.runner, ui, args.scope, &spec, args.yes)?
            }
            ClientKind::Codex => codex::register(ui, &env.codex_home, &spec, args.yes)?,
        };
        if registered {
            ui.say(&format!(
                "Done: {} now runs `{}` as MCP server `{}`. Restart the client to pick it up.",
                client.display_name(),
                spec.display(),
                spec.name
            ));
        } else {
            ui.say(&format!(
                "{} config was not changed. The key and the profile are kept; re-run \
                 `appstore-connect-mcp connect {} --profile {profile}` to register later.",
                client.display_name(),
                client.name()
            ));
        }
    }
    ui.say(&format!(
        "Change the access and the other settings of the profile in `{EXE_STEM} ui`."
    ));

    // Один раз за запуск и только для файла, прочитанного в этом запуске.
    if let Some(new_key) = new_key {
        offer_to_delete_key_file(ui, &new_key.file);
    }
    Ok(())
}

/// Ключ профиля: рабочий сохранённый используется как есть, иначе принимается новый.
/// Записывает Key ID и тип ключа в `settings`. Возвращает новый ключ, если он был прочитан
/// из файла в этом запуске.
async fn profile_key<V: KeyVerifier>(
    store: &dyn KeyStore,
    verifier: Option<&V>,
    ui: &mut dyn Ui,
    guide: &Guide,
    input: &KeyInput<'_>,
    profile: &str,
    settings: &mut ProfileSettings,
) -> anyhow::Result<Option<NewKey>> {
    let stored = match store.get(profile) {
        Ok(pem) => Some(pem),
        Err(AuthError::NotFound { .. }) => None,
        Err(AuthError::Corrupted { .. }) => {
            ui.say(&format!(
                "The value stored for profile `{profile}` is not a valid API key; a new key is \
                 needed."
            ));
            None
        }
        Err(err) => return Err(err.into()),
    };

    match (stored, input.key_file) {
        (Some(_), Some(_)) => ui.say(&format!(
            "Profile `{profile}` already has an API key in the system keychain; it will be \
             replaced with the key from --key-file."
        )),
        (Some(pem), None) => {
            let key_id = resolve_stored_key_id(ui, input, settings)?;
            let issuer = resolve_issuer(ui, input, settings)?;
            let key = ApiKey::new(&pem, key_id, issuer)?;
            ui.say(&format!(
                "Profile `{profile}` already has an API key in the system keychain (Key ID {}).",
                key.key_id().as_str()
            ));
            match verifier {
                None => {
                    ui.say("Keeping the stored key (not checked: --no-verify).");
                    remember_key(settings, &key);
                    return Ok(None);
                }
                Some(verifier) => match verifier.check(&key).await {
                    Ok(outcome) => {
                        ui.say(&format!("The stored key works: {outcome}. Keeping it."));
                        remember_key(settings, &key);
                        return Ok(None);
                    }
                    Err(err) => ui.say(&format!(
                        "The stored key does not work ({err:#}); a new key is needed."
                    )),
                },
            }
        }
        (None, _) => {}
    }

    if input.key_file.is_none() && !ui.is_interactive() {
        bail!(
            "profile `{profile}` has no working API key; pass --key-file \
             <AuthKey_XXXXXXXXXX.p8> (create a key at {API_KEYS_URL})"
        );
    }
    let new_key = store_new_key(store, verifier, ui, guide, profile, input, settings).await?;
    remember_key(settings, &new_key.key);
    Ok(Some(new_key))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use appstore_connect_api::PrivateKeyPem;
    use appstore_connect_api::auth::MemoryStore;
    use mcp_kit::{AccessLevel, Limits, ProfileAccess, ProfileConfig};

    use super::*;
    use crate::browser::{BrowserDecision, SkipReason};
    use crate::clients::TEST_EXE;
    use crate::clients::claude::testing::FakeRunner;
    use crate::profiles::DEFAULT_PROFILE;
    use crate::testing::generated_key_pem;
    use crate::ui::testing::ScriptedUi;
    use crate::verify::testing::FakeVerifier;

    const KEY_ID: &str = "TESTKEY123";
    const ISSUER: &str = "01234567-89ab-cdef-0123-456789abcdef";

    struct Fixture {
        dir: tempfile::TempDir,
        store: MemoryStore,
        repo: ProfileRepo,
        verifier: FakeVerifier,
        no_verify: bool,
        runner: FakeRunner,
        ui: ScriptedUi,
        codex_home: PathBuf,
        browser: BrowserDecision,
        /// Каталог загрузок мастера; `None` — файл не ищется.
        downloads: Option<PathBuf>,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            Self {
                store: MemoryStore::new(),
                repo: ProfileRepo::in_dir(dir.path().join("config")),
                verifier: FakeVerifier {
                    valid_key_id: KEY_ID.into(),
                },
                no_verify: false,
                runner: FakeRunner::default(),
                ui: ScriptedUi::default(),
                codex_home: dir.path().join("codex"),
                browser: BrowserDecision::Skip(SkipReason::Flag),
                downloads: None,
                dir,
            }
        }

        /// Терминал с ответами `values`.
        fn answers(&mut self, values: &[&str]) {
            self.ui = ScriptedUi::answering(values);
        }

        /// Файл ключа `name` со сгенерированным ключом; возвращает путь и PEM.
        fn key_file(&self, name: &str) -> (PathBuf, String) {
            let pem = generated_key_pem();
            let path = self.dir.path().join(name);
            fs::write(&path, &pem).unwrap();
            (path, pem)
        }

        /// Профиль с уже сохранённым ключом (как после `auth login`).
        fn with_stored_key(self, profile: &str) -> Self {
            self.store
                .set(
                    profile,
                    &PrivateKeyPem::parse(&generated_key_pem()).unwrap(),
                )
                .unwrap();
            self.repo
                .upsert(
                    profile,
                    ProfileSettings {
                        key_id: Some(KEY_ID.into()),
                        issuer_id: Some(ISSUER.into()),
                        vendor_number: Some("80000001".into()),
                        ..Default::default()
                    },
                )
                .unwrap();
            self
        }

        async fn connect(&mut self, args: &ConnectArgs) -> anyhow::Result<()> {
            let paths = self.paths();
            let mut env = ConnectEnv {
                store: &self.store,
                repo: &self.repo,
                verifier: (!self.no_verify).then_some(&self.verifier),
                runner: &mut self.runner,
                ui: &mut self.ui,
                exe: PathBuf::from(TEST_EXE),
                codex_home: self.codex_home.clone(),
                paths,
                guide: Guide {
                    browser: self.browser,
                    downloads: self.downloads.clone(),
                },
            };
            connect(&mut env, args).await
        }

        fn paths(&self) -> ConfigPaths {
            ConfigPaths {
                claude_json: Some(self.dir.path().join(".claude.json")),
                project_mcp_json: Some(self.dir.path().join(".mcp.json")),
                codex_config: None,
            }
        }

        /// Запись `appstore-connect` в файле Claude Code области `scope`.
        fn claude_entry(&self, scope: Scope, command: &str, args: &[&str], env: &[&str]) {
            let env: serde_json::Map<_, _> = env
                .iter()
                .map(|name| ((*name).to_owned(), "secret-value".into()))
                .collect();
            let json = serde_json::json!({ "mcpServers": { "appstore-connect": {
                "command": command, "args": args, "env": env
            } } });
            let path = match scope {
                Scope::User => self.paths().claude_json,
                Scope::Project => self.paths().project_mcp_json,
            };
            fs::write(path.unwrap(), json.to_string()).unwrap();
        }

        fn codex_config(&self) -> Option<String> {
            fs::read_to_string(codex::config_path(&self.codex_home)).ok()
        }

        fn settings(&self, profile: &str) -> ProfileSettings {
            self.repo.get(profile).unwrap().unwrap()
        }
    }

    fn args(client: ClientKind) -> ConnectArgs {
        ConnectArgs {
            client,
            profile: ProfileArg {
                profile: DEFAULT_PROFILE.into(),
            },
            name: None,
            scope: Scope::User,
            key_file: None,
            key_id: None,
            issuer_id: None,
            individual: false,
            vendor_number: None,
            yes: false,
            no_verify: false,
            no_browser: false,
            no_input: false,
        }
    }

    /// Аргументы `serve` в TOML-записи Codex.
    fn toml_args(args: &[&str]) -> String {
        format!("args = {args:?}")
    }

    fn with_key_file(mut args: ConnectArgs, path: &Path) -> ConnectArgs {
        args.key_file = Some(path.to_path_buf());
        args
    }

    #[tokio::test]
    async fn first_codex_run_opens_the_keys_page_and_stores_key_and_config() {
        let mut fx = Fixture::new();
        fx.browser = BrowserDecision::Open;
        let (key_file, pem) = fx.key_file("AuthKey_TESTKEY123.p8");
        let quoted = format!("'{}'", key_file.display());
        // Путь к ключу, Issuer ID, запись конфига — да, удалить файл — нет.
        fx.answers(&[&quoted, ISSUER, "y", "n"]);
        let mut args = args(ClientKind::Codex);
        args.vendor_number = Some("80000002".into());

        fx.connect(&args).await.unwrap();

        assert_eq!(fx.ui.opened, [API_KEYS_URL]);
        assert_eq!(fx.store.get(DEFAULT_PROFILE).unwrap().expose(), pem);
        let settings = fx.settings(DEFAULT_PROFILE);
        assert_eq!(settings.key_id.as_deref(), Some(KEY_ID));
        assert_eq!(settings.issuer_id.as_deref(), Some(ISSUER));
        assert_eq!(settings.vendor_number.as_deref(), Some("80000002"));
        assert_eq!(settings.client.as_deref(), Some("codex"));
        // Новый профиль: только чтение, наборы по запросу.
        assert_eq!(settings.config(), ProfileSettings::new_profile().config());

        let config = fx.codex_config().unwrap();
        assert!(
            config.contains("[mcp_servers.appstore-connect]"),
            "{config}"
        );
        assert!(
            config.contains(&toml_args(&["serve", "--profile", "default"])),
            "{config}"
        );
        assert_eq!(
            fx.ui.questions.len(),
            4,
            "the key file deletion is offered once: {:?}",
            fx.ui.questions
        );
        assert!(fx.ui.questions[3].contains("Delete the key file"));
        assert_eq!(
            fx.ui
                .questions
                .iter()
                .filter(|q| q.contains("Delete the key file"))
                .count(),
            1
        );
        assert!(key_file.exists());
        let output = fx.ui.text();
        assert!(output.contains("Admin role"), "{output}");
        assert!(
            output.contains("Key ID: TESTKEY123 (from the file name)"),
            "{output}"
        );
        assert!(output.contains("Key is valid"), "{output}");
        assert!(output.contains("`appstore-connect-mcp ui`"), "{output}");
        // Ключ не выводится и не попадает ни в конфиг клиента, ни в профили.
        let secret_line = pem.lines().nth(1).unwrap();
        assert!(!output.contains(secret_line));
        assert!(!config.contains(secret_line));
        assert!(!config.contains("PRIVATE KEY"));
        let profiles = fs::read_to_string(fx.repo.path()).unwrap();
        assert!(!profiles.contains("PRIVATE KEY"), "{profiles}");
        assert!(fx.runner.calls.is_empty());
    }

    #[tokio::test]
    async fn rerun_reuses_working_key_and_keeps_the_settings() {
        let mut fx = Fixture::new().with_stored_key(DEFAULT_PROFILE);
        let before = fx.store.get(DEFAULT_PROFILE).unwrap();
        let config = ProfileConfig {
            access: ProfileAccess::new(AccessLevel::Destructive, vec![fx.dir.path().into()]),
            toolsets: vec!["apps".into()],
            dynamic_toolsets: false,
            tools_file: vec![fx.dir.path().join("tools.toml")],
            limits: Limits {
                timeout: Some(30),
                max_response_bytes: Some(1000),
                log_level: Some("info".into()),
            },
        };
        let mut settings = fx.settings(DEFAULT_PROFILE);
        settings.set_config(&config);
        fx.repo.upsert(DEFAULT_PROFILE, settings).unwrap();
        fx.answers(&["y"]);
        let mut args = args(ClientKind::Codex);
        fx.connect(&args).await.unwrap();

        // Ни пути к ключу, ни удаления файла: только запись конфига.
        assert_eq!(fx.ui.questions, ["Write the Codex config?"]);
        assert!(fx.ui.opened.is_empty());
        let text = fx.ui.text();
        assert!(text.contains("already has an API key"), "{text}");
        assert!(text.contains("The stored key works"), "{text}");
        assert_eq!(fx.store.get(DEFAULT_PROFILE).unwrap(), before);
        let settings = fx.settings(DEFAULT_PROFILE);
        assert_eq!(settings.config(), config);
        assert_eq!(settings.vendor_number.as_deref(), Some("80000001"));
        assert!(fx.codex_config().unwrap().contains(&toml_args(&[
            "serve",
            "--profile",
            "default"
        ])));

        // Ещё раз с --yes: без вопросов, конфиг не меняется.
        args.yes = true;
        fx.ui = ScriptedUi::default();
        fx.connect(&args).await.unwrap();
        assert!(fx.ui.questions.is_empty());
        assert!(
            fx.ui.text().contains("already up to date"),
            "{}",
            fx.ui.text()
        );
    }

    #[tokio::test]
    async fn broken_stored_key_is_replaced() {
        let mut fx = Fixture::new().with_stored_key(DEFAULT_PROFILE);
        // Профиль указывает на другой Key ID: проверка не проходит.
        let mut settings = fx.settings(DEFAULT_PROFILE);
        settings.key_id = Some("OTHERKEY99".into());
        fx.repo.upsert(DEFAULT_PROFILE, settings).unwrap();

        let (key_file, pem) = fx.key_file("AuthKey_TESTKEY123.p8");
        fx.answers(&[&key_file.display().to_string(), "y", ""]);
        fx.connect(&args(ClientKind::Codex)).await.unwrap();
        let text = fx.ui.text();
        assert!(text.contains("does not work"), "{text}");
        assert!(text.contains("API key replaced"), "{text}");
        assert_eq!(fx.store.get(DEFAULT_PROFILE).unwrap().expose(), pem);
        assert_eq!(fx.settings(DEFAULT_PROFILE).key_id.as_deref(), Some(KEY_ID));
        // Issuer ID — из профиля, файл ключа оставлен (ответ по умолчанию).
        assert!(text.contains("(from the profile)"), "{text}");
        assert!(key_file.exists());
    }

    #[tokio::test]
    async fn key_file_flag_replaces_stored_key_without_questions() {
        let mut fx = Fixture::new().with_stored_key("work");
        let (key_file, pem) = fx.key_file("AuthKey_TESTKEY123.p8");
        let mut args = with_key_file(args(ClientKind::Codex), &key_file);
        args.profile.profile = "work".into();
        args.yes = true;
        fx.connect(&args).await.unwrap();
        assert!(fx.ui.questions.is_empty());
        assert_eq!(fx.store.get("work").unwrap().expose(), pem);
        // Без терминала файл ключа не трогается.
        assert!(key_file.exists());
        let config = fx.codex_config().unwrap();
        assert!(config.contains("[mcp_servers.asc-work]"), "{config}");
        assert!(
            config.contains(&toml_args(&["serve", "--profile", "work"])),
            "{config}"
        );
    }

    #[tokio::test]
    async fn non_interactive_run_without_key_explains_what_to_pass() {
        let mut fx = Fixture::new();
        let err = fx
            .connect(&args(ClientKind::Codex))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("--key-file"), "{err}");
        assert!(err.contains(API_KEYS_URL), "{err}");
        assert!(fx.codex_config().is_none());
        assert_eq!(fx.repo.get(DEFAULT_PROFILE).unwrap(), None);
    }

    #[tokio::test]
    async fn invalid_key_is_not_stored_and_client_is_not_changed() {
        let mut fx = Fixture::new();
        let (key_file, _) = fx.key_file("AuthKey_WRONGKEY99.p8");
        let mut args = with_key_file(args(ClientKind::Codex), &key_file);
        args.issuer_id = Some(ISSUER.into());
        args.yes = true;
        let err = fx.connect(&args).await.unwrap_err().to_string();
        assert!(err.contains("rejected the key"), "{err}");
        assert!(err.contains("Nothing was stored"), "{err}");
        assert!(!fx.store.contains(DEFAULT_PROFILE).unwrap());
        assert!(fx.codex_config().is_none());
        assert_eq!(fx.repo.get(DEFAULT_PROFILE).unwrap(), None);
    }

    #[tokio::test]
    async fn no_verify_stores_unchecked_key() {
        let mut fx = Fixture::new();
        fx.no_verify = true;
        let (key_file, _) = fx.key_file("AuthKey_WRONGKEY99.p8");
        let mut args = with_key_file(args(ClientKind::Codex), &key_file);
        args.individual = true;
        args.no_verify = true;
        args.yes = true;
        fx.connect(&args).await.unwrap();
        assert!(fx.store.contains(DEFAULT_PROFILE).unwrap());
        let settings = fx.settings(DEFAULT_PROFILE);
        assert!(settings.individual);
        assert_eq!(settings.key_id.as_deref(), Some("WRONGKEY99"));
        assert!(fx.ui.text().contains("--no-verify"));
    }

    #[tokio::test]
    async fn an_entry_with_removed_flags_is_replaced_without_questions() {
        let mut fx = Fixture::new().with_stored_key(DEFAULT_PROFILE);
        let before = fx.settings(DEFAULT_PROFILE).config();
        fs::create_dir_all(&fx.codex_home).unwrap();
        fs::write(
            codex::config_path(&fx.codex_home),
            format!(
                "[mcp_servers.appstore-connect]\ncommand = {TEST_EXE:?}\n{}\n",
                toml_args(&[
                    "serve",
                    "--profile",
                    "default",
                    "--allow-write",
                    "--toolsets",
                    "apps",
                    "--dynamic-toolsets"
                ])
            ),
        )
        .unwrap();
        let mut args = args(ClientKind::Codex);
        args.yes = true;
        fx.connect(&args).await.unwrap();
        assert!(fx.ui.questions.is_empty());
        let config = fx.codex_config().unwrap();
        assert!(
            config.contains(&toml_args(&["serve", "--profile", "default"])),
            "{config}"
        );
        // Флаги прежней записи в профиль не переносятся.
        assert_eq!(fx.settings(DEFAULT_PROFILE).config(), before);
    }

    #[tokio::test]
    async fn ssh_session_only_prints_the_link() {
        let mut fx = Fixture::new();
        fx.browser = BrowserDecision::Skip(SkipReason::Ssh);
        let (key_file, _) = fx.key_file("AuthKey_TESTKEY123.p8");
        fx.answers(&[&key_file.display().to_string(), "", "n"]);
        let mut args = args(ClientKind::Codex);
        args.yes = true;
        fx.connect(&args).await.unwrap();
        assert!(fx.ui.opened.is_empty());
        let text = fx.ui.text();
        assert!(text.contains(API_KEYS_URL), "{text}");
        assert!(text.contains("SSH session"), "{text}");
        // Пустой Issuer ID — индивидуальный ключ.
        assert!(fx.settings(DEFAULT_PROFILE).individual);
    }

    #[tokio::test]
    async fn browser_failure_only_prints_the_link() {
        let mut fx = Fixture::new();
        fx.browser = BrowserDecision::Open;
        let (key_file, _) = fx.key_file("AuthKey_TESTKEY123.p8");
        fx.answers(&[&key_file.display().to_string(), ISSUER, "n"]);
        fx.ui.open_fails = true;
        let mut args = args(ClientKind::Codex);
        args.yes = true;
        fx.connect(&args).await.unwrap();
        let text = fx.ui.text();
        assert!(text.contains("Could not open a browser"), "{text}");
        assert!(fx.store.contains(DEFAULT_PROFILE).unwrap());
    }

    #[tokio::test]
    async fn key_file_and_issuer_flags_skip_the_guide() {
        let mut fx = Fixture::new();
        fx.browser = BrowserDecision::Open;
        let (key_file, _) = fx.key_file("AuthKey_TESTKEY123.p8");
        fx.answers(&["y"]);
        let mut args = with_key_file(args(ClientKind::Codex), &key_file);
        args.issuer_id = Some(ISSUER.into());
        args.yes = true;
        fx.connect(&args).await.unwrap();
        assert!(fx.ui.opened.is_empty());
        let text = fx.ui.text();
        assert!(!text.contains(API_KEYS_URL), "{text}");
        assert!(!text.contains("Step 1 of 4"), "{text}");
        assert!(!text.contains("vendor number"), "{text}");
        // Удалить файл — да: он удаляется после регистрации.
        assert!(!key_file.exists());
        assert!(text.contains("Deleted"), "{text}");
    }

    #[tokio::test]
    async fn no_input_needs_yes_and_never_asks() {
        let mut fx = Fixture::new();
        fx.browser = BrowserDecision::Open;
        let (key_file, _) = fx.key_file("AuthKey_TESTKEY123.p8");
        let mut quiet = with_key_file(args(ClientKind::Codex), &key_file);
        quiet.no_input = true;
        let err = fx.connect(&quiet).await.unwrap_err().to_string();
        assert!(err.contains("add --yes"), "{err}");

        quiet.yes = true;
        let err = fx.connect(&quiet).await.unwrap_err().to_string();
        assert!(
            err.contains("--issuer-id <UUID> (or --individual)"),
            "{err}"
        );
        assert!(!fx.store.contains(DEFAULT_PROFILE).unwrap());

        quiet.issuer_id = Some(ISSUER.into());
        fx.answers(&[]);
        fx.connect(&quiet).await.unwrap();
        assert!(fx.ui.questions.is_empty(), "{:?}", fx.ui.questions);
        assert!(fx.ui.opened.is_empty());
        assert!(fx.codex_config().is_some());
        assert!(key_file.exists());
    }

    #[tokio::test]
    async fn missing_issuer_id_shows_where_to_find_it() {
        let mut fx = Fixture::new();
        fx.browser = BrowserDecision::Open;
        let (key_file, _) = fx.key_file("AuthKey_TESTKEY123.p8");
        // Неверный Issuer ID переспрашивается.
        fx.answers(&["not-a-uuid", ISSUER, "n"]);
        let mut args = with_key_file(args(ClientKind::Codex), &key_file);
        args.yes = true;
        fx.connect(&args).await.unwrap();
        assert_eq!(fx.ui.opened, [API_KEYS_URL]);
        let text = fx.ui.text();
        assert!(text.contains("above the list of team keys"), "{text}");
        assert!(text.contains("is not an Issuer ID"), "{text}");
        assert!(!text.contains("Step 1 of 4"), "{text}");
        assert_eq!(
            fx.settings(DEFAULT_PROFILE).issuer_id.as_deref(),
            Some(ISSUER)
        );
    }

    #[tokio::test]
    async fn declined_config_write_keeps_key_and_profile() {
        let mut fx = Fixture::new().with_stored_key(DEFAULT_PROFILE);
        fx.answers(&["n"]);
        fx.connect(&args(ClientKind::Codex)).await.unwrap();
        assert!(fx.codex_config().is_none());
        assert!(fx.store.contains(DEFAULT_PROFILE).unwrap());
        assert_eq!(
            fx.settings(DEFAULT_PROFILE).client.as_deref(),
            Some("codex")
        );
        assert!(fx.ui.text().contains("config was not changed"));
    }

    #[tokio::test]
    async fn existing_codex_config_is_preserved() {
        let mut fx = Fixture::new().with_stored_key(DEFAULT_PROFILE);
        fs::create_dir_all(&fx.codex_home).unwrap();
        let existing =
            "# my settings\nmodel = \"gpt-5\"\n\n[mcp_servers.other]\ncommand = \"npx\"  # keep\n";
        fs::write(codex::config_path(&fx.codex_home), existing).unwrap();
        let mut args = args(ClientKind::Codex);
        args.yes = true;
        fx.connect(&args).await.unwrap();
        let config = fx.codex_config().unwrap();
        assert!(config.starts_with(existing), "{config}");
        assert!(
            config.contains("[mcp_servers.appstore-connect]"),
            "{config}"
        );
    }

    #[tokio::test]
    async fn claude_flow_with_custom_name_and_project_scope() {
        let mut fx = Fixture::new().with_stored_key("work");
        fx.answers(&["y"]);
        let mut args = args(ClientKind::ClaudeCode);
        args.profile.profile = "work".into();
        args.scope = Scope::Project;
        args.name = Some("asc-team".into());
        fx.connect(&args).await.unwrap();

        assert_eq!(
            fx.runner.calls,
            [
                vec!["--version".to_owned()],
                claude::add_args(
                    Scope::Project,
                    &ServerSpec {
                        name: "asc-team".into(),
                        profile: "work".into(),
                        command: TEST_EXE.into(),
                        args: vec!["serve".into(), "--profile".into(), "work".into()],
                    }
                )
            ]
        );
        assert_eq!(fx.settings("work").client.as_deref(), Some("claude-code"));
        assert!(fx.codex_config().is_none());
    }

    #[tokio::test]
    async fn a_claude_entry_that_would_lose_its_environment_is_not_replaced() {
        for scope in [Scope::User, Scope::Project] {
            for profile in ["default", "work"] {
                let mut fx = Fixture::new().with_stored_key(DEFAULT_PROFILE);
                let before = fx.settings(DEFAULT_PROFILE);
                fx.claude_entry(
                    scope,
                    "/old/appstore-connect-mcp",
                    &["serve", "--profile", profile],
                    &["HTTPS_PROXY", crate::profiles::PROFILE_ENV, "RUST_LOG"],
                );
                for yes in [false, true] {
                    let mut args = args(ClientKind::ClaudeCode);
                    args.scope = scope;
                    args.yes = yes;
                    let err = fx.connect(&args).await.unwrap_err().to_string();
                    for part in [
                        "`appstore-connect`".to_owned(),
                        "(HTTPS_PROXY, RUST_LOG)".to_owned(),
                        "would lose them".to_owned(),
                        ServerSpec::new("x", Path::new(TEST_EXE), DEFAULT_PROFILE)
                            .unwrap()
                            .display(),
                        format!(
                            "`claude mcp remove --scope {} appstore-connect`",
                            scope.as_str()
                        ),
                    ] {
                        assert!(err.contains(&part), "{part}: {err}");
                    }
                    assert!(!err.contains("secret-value"), "{err}");
                }
                // Ни вызовов `claude`, ни вопросов, ни изменений профиля.
                assert!(fx.runner.calls.is_empty(), "{:?}", fx.runner.calls);
                assert!(fx.ui.output.is_empty() && fx.ui.questions.is_empty());
                assert_eq!(fx.settings(DEFAULT_PROFILE), before);
            }
        }
    }

    #[tokio::test]
    async fn the_same_claude_entry_is_left_alone() {
        for scope in [Scope::User, Scope::Project] {
            let mut fx = Fixture::new().with_stored_key(DEFAULT_PROFILE);
            let serve = ["serve", "--profile", DEFAULT_PROFILE];
            fx.claude_entry(scope, TEST_EXE, &serve, &["HTTPS_PROXY"]);
            let mut args = args(ClientKind::ClaudeCode);
            args.scope = scope;
            // Остальное `connect` делает как обычно.
            args.vendor_number = Some("80000002".into());
            fx.connect(&args).await.unwrap();
            assert!(fx.runner.calls.is_empty(), "{:?}", fx.runner.calls);
            assert!(fx.ui.questions.is_empty(), "{:?}", fx.ui.questions);
            let text = fx.ui.text();
            assert!(text.contains("config was not changed"), "{text}");
            assert!(!text.contains("Done:"), "{text}");
            assert_eq!(
                fx.settings(DEFAULT_PROFILE).vendor_number.as_deref(),
                Some("80000002")
            );
        }
    }

    #[tokio::test]
    async fn other_claude_entries_are_registered_as_before() {
        let own = "/old/appstore-connect-mcp";
        let serve = ["serve", "--profile", DEFAULT_PROFILE];
        for (scope, command, env) in [
            (Scope::User, own, &[][..]),
            // Переменную профиля заменяет `--profile`.
            (Scope::User, own, &[crate::profiles::PROFILE_ENV][..]),
            // Другая область и чужая запись: о них спросит `claude::register`.
            (Scope::Project, own, &["HTTPS_PROXY"][..]),
            (Scope::User, "npx", &["HTTPS_PROXY"][..]),
        ] {
            let mut fx = Fixture::new().with_stored_key(DEFAULT_PROFILE);
            fx.claude_entry(scope, command, &serve, env);
            let mut args = args(ClientKind::ClaudeCode);
            args.yes = true;
            fx.connect(&args).await.unwrap();
            let spec = ServerSpec::new("appstore-connect", Path::new(TEST_EXE), DEFAULT_PROFILE);
            assert_eq!(
                fx.runner.calls,
                [
                    vec!["--version".to_owned()],
                    claude::add_args(Scope::User, &spec.unwrap())
                ]
            );
        }
    }

    #[tokio::test]
    async fn an_unreadable_claude_config_is_an_error() {
        let mut fx = Fixture::new().with_stored_key(DEFAULT_PROFILE);
        fs::write(fx.paths().claude_json.unwrap(), "{").unwrap();
        let mut args = args(ClientKind::ClaudeCode);
        args.yes = true;
        let err = fx.connect(&args).await.unwrap_err().to_string();
        assert!(err.contains(".claude.json"), "{err}");
        assert!(err.contains("nothing was changed"), "{err}");
        assert!(fx.runner.calls.is_empty());

        // Файл другой области не мешает.
        args.scope = Scope::Project;
        fx.connect(&args).await.unwrap();
        assert_eq!(fx.runner.calls.len(), 2);
    }

    #[tokio::test]
    async fn long_server_name_is_warned_about() {
        let mut fx = Fixture::new().with_stored_key("production-account");
        let mut args = args(ClientKind::ClaudeCode);
        args.profile.profile = "production-account".into();
        args.yes = true;
        fx.connect(&args).await.unwrap();
        let text = fx.ui.text();
        assert!(
            text.contains("server name `asc-production-account` is longer than 17"),
            "{text}"
        );
        assert!(fx.runner.calls.len() == 2, "{:?}", fx.runner.calls);
    }

    #[tokio::test]
    async fn claude_missing_cli_fails_before_questions() {
        let mut fx = Fixture::new();
        fx.runner.results = [claude::CommandOutput {
            success: false,
            stderr: "broken".into(),
            ..Default::default()
        }]
        .into();
        let err = fx.connect(&args(ClientKind::ClaudeCode)).await.unwrap_err();
        assert!(err.to_string().contains("broken"), "{err}");
        assert!(fx.ui.output.is_empty());
        assert!(fx.ui.questions.is_empty());
    }

    #[tokio::test]
    async fn invalid_input_fails_before_questions() {
        let mut cases = Vec::new();
        let mut codex_project = args(ClientKind::Codex);
        codex_project.scope = Scope::Project;
        cases.push((codex_project, "--scope user"));
        let mut profile = args(ClientKind::Codex);
        profile.profile.profile = "--evil".into();
        cases.push((profile, "invalid profile name"));
        let mut name = args(ClientKind::Codex);
        name.name = Some("a b".into());
        cases.push((name, "invalid server name"));
        let mut long_profile = args(ClientKind::Codex);
        long_profile.profile.profile = "x".repeat(64);
        cases.push((long_profile, "--name"));
        let mut key_id = args(ClientKind::Codex);
        key_id.key_id = Some("bad id".into());
        cases.push((key_id, "invalid Key ID"));
        let mut issuer = args(ClientKind::Codex);
        issuer.issuer_id = Some("nope".into());
        cases.push((issuer, "invalid Issuer ID"));
        let mut vendor = args(ClientKind::Codex);
        vendor.vendor_number = Some("12ab".into());
        cases.push((vendor, "invalid vendor number"));

        for (args, expected) in cases {
            let mut fx = Fixture::new();
            fx.answers(&[]);
            let err = fx.connect(&args).await.unwrap_err();
            assert!(format!("{err:#}").contains(expected), "{expected}: {err:#}");
            assert!(fx.ui.output.is_empty());
            assert!(fx.ui.questions.is_empty());
            assert_eq!(fx.repo.get(DEFAULT_PROFILE).unwrap(), None);
        }
    }
}
