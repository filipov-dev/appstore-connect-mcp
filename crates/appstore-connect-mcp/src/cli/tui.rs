//! `appstore-connect-mcp ui` — TUI профилей ([`mcp_kit::tui`]): профили, все настройки
//! сервера с одобрением прав на macOS, регистрации в Claude Code и Codex, проверка ключа в
//! App Store Connect и инструменты с вызовом. Настройки `serve` меняются только здесь.
//!
//! Здесь только сервисная часть ([`AscAdapter`]): чтение и запись `profiles.toml`, проверка
//! настроек, состояние ключа (без самого ключа), проверка ключа запросами к API, сборка
//! сервера и исправление регистраций. Сервер для инструментов собирается так же, как для
//! `call`.

use std::path::{Path, PathBuf};

use anyhow::anyhow;
use appstore_connect_api::auth::{KeyStore, KeyringStore};
use appstore_connect_mcp_core::available_toolsets;
use clap::Args;
use mcp_kit::approval;
use mcp_kit::call::Session;
use mcp_kit::registrations::{self, Registration, ServerIdentity};
use mcp_kit::removed;
use mcp_kit::settings::{ProfileConfig, SettingsSpec, ToolsetChoice};
use mcp_kit::tui::{self, Field, ProfileView, ServiceAdapter};
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Tool};
use serde_json::{Value, json};

use crate::cli::serve::{self, Caller, Setup};
use crate::clients::claude::{self, CommandRunner, SystemRunner};
use crate::clients::{EXE_STEM, Scope, ServerSpec, codex, shell_join};
use crate::profiles::{DEFAULT_PROFILE, PROFILE_ENV, ProfileRepo, ProfileSettings};
use crate::ui::CaptureUi;

const UI_HELP: &str = "\
All settings of the server are changed here. Tabs: 1 Profile, 2 Settings, 3 Clients, 4 \
Account, 5 Tools.

Profile shows the account data of the profile, the state of the API key (never the key) and \
the approval of the access. Account shows what the key can see in App Store Connect, and Tools \
the tools the profile gives the agent; Enter there calls one.

Settings: the access (read, write or destructive) and the extra directories for local files, \
the toolsets, the custom tools files, the request timeout, the response limit and the log \
level. Right arrow goes to the rows, Enter or Space changes a row, x removes or resets it; r, w \
and d set the access level, a adds a directory, t adds a tools file, * enables all toolsets, 0 \
returns to the default ones; u discards the changes, s saves them. On macOS, saving more access \
than was approved asks for Touch ID or the macOS password; access that is not approved does not \
take effect. Restart the MCP client to use the new settings.

Clients shows where the server is registered in Claude Code and Codex. Entries made by older \
versions with options that are gone run without the tools of the server: f registers the \
selected entry again with `serve --profile <name>` only. Check the settings of the profile \
afterwards: it may not have what those options set.";

#[derive(Debug, Clone, Args)]
#[command(after_help = UI_HELP)]
pub struct UiArgs {}

pub async fn run(_args: UiArgs) -> anyhow::Result<()> {
    let adapter = AscAdapter {
        repo: ProfileRepo::open_default()?,
        keys: &KeyringStore,
        exe: std::env::current_exe()
            .map_err(|err| anyhow!("cannot determine the path of appstore-connect-mcp: {err}"))?,
        codex_home: codex::default_codex_home().ok(),
    };
    tui::run(&adapter).await.map_err(|err| anyhow!(err))
}

/// Сервисная часть TUI для App Store Connect.
pub struct AscAdapter<'a> {
    pub repo: ProfileRepo,
    pub keys: &'a dyn KeyStore,
    /// Путь к бинарнику для повторной регистрации.
    pub exe: PathBuf,
    /// `$CODEX_HOME`; `None` — не определить (тогда Codex не регистрируется заново).
    pub codex_home: Option<PathBuf>,
}

impl AscAdapter<'_> {
    /// Сервер с настройками профиля, как для `call`.
    fn setup(&self, profile: &str) -> anyhow::Result<Setup> {
        let settings = self.repo.settings(profile)?;
        let approvals = approval::platform_store(EXE_STEM);
        Setup::load(
            profile,
            &settings,
            Caller::Console,
            self.keys,
            &self.repo,
            approvals.as_deref(),
        )
    }

    async fn session(&self, profile: &str) -> Result<Session, String> {
        let setup = self.setup(profile).map_err(|err| format!("{err:#}"))?;
        let server = setup.server().map_err(|err| format!("{err:#}"))?;
        Session::start(server).await.map_err(|err| err.to_string())
    }

    fn profile_fields(&self, name: &str, settings: &ProfileSettings) -> Vec<Field> {
        let key = match self.keys.contains(name) {
            Ok(true) => "stored in the system keychain".to_owned(),
            Ok(false) => format!("missing: run `appstore-connect-mcp auth login --profile {name}`"),
            Err(err) => format!("cannot check the keychain: {err}"),
        };
        let issuer = match (&settings.issuer_id, settings.individual) {
            (_, true) => "individual key".to_owned(),
            (Some(id), false) => format!("team key, Issuer ID {id}"),
            (None, false) => "not set".to_owned(),
        };
        vec![
            Field::new("API key", key),
            Field::new(
                "Key ID",
                settings.key_id.clone().unwrap_or_else(|| "not set".into()),
            ),
            Field::new("Key type", issuer),
            Field::new(
                "Vendor number",
                settings
                    .vendor_number
                    .clone()
                    .unwrap_or_else(|| "not set".into()),
            ),
            Field::new(
                "Connected to",
                settings.client.clone().unwrap_or_else(|| "-".into()),
            ),
        ]
    }
}

impl ServiceAdapter for AscAdapter<'_> {
    fn bin(&self) -> &str {
        EXE_STEM
    }

    fn service_name(&self) -> &str {
        "App Store Connect"
    }

    fn identity(&self) -> ServerIdentity<'_> {
        ServerIdentity {
            exe_stem: EXE_STEM,
            default_profile: DEFAULT_PROFILE,
            profile_env: PROFILE_ENV,
        }
    }

    fn load_profiles(&self) -> Result<Vec<ProfileView>, String> {
        let profiles = self.repo.list().map_err(|err| format!("{err:#}"))?;
        Ok(profiles
            .iter()
            .map(|(name, settings)| ProfileView {
                name: name.clone(),
                config: settings.config(),
                fields: self.profile_fields(name, settings),
            })
            .collect())
    }

    fn settings(&self) -> SettingsSpec {
        SettingsSpec {
            toolsets: available_toolsets()
                .into_iter()
                .map(|toolset| ToolsetChoice {
                    slug: toolset.slug.to_owned(),
                    description: toolset.description.to_owned(),
                    default: toolset.default,
                })
                .collect(),
            dynamic_toolsets: true,
            grants: Vec::new(),
        }
    }

    fn check_config(&self, config: &ProfileConfig) -> Result<(), String> {
        serve::check_config(config, &self.repo).map_err(|err| format!("{err:#}"))
    }

    fn save_config(&self, profile: &str, config: &ProfileConfig) -> Result<(), String> {
        let save = || {
            let mut settings = self.repo.settings(profile)?;
            settings.set_config(config);
            self.repo.upsert(profile, settings)
        };
        save().map_err(|err| format!("{err:#}"))
    }

    async fn check_account(&self, profile: &str) -> Result<Vec<Field>, String> {
        let session = self.session(profile).await?;
        let mut fields = Vec::new();
        for (label, path, hint) in ACCOUNT_PROBES {
            let arguments = object(json!({
                "path": path,
                "jq": ".meta.paging.total // (.data | length)",
            }));
            let value = match session.call("api_request", arguments).await {
                Ok(result) => probe_text(&result, hint),
                Err(err) => format!("failed: {err}"),
            };
            fields.push(Field::new(*label, value));
        }
        session.close().await;
        fields.push(Field::new(
            "Key role",
            "App Store Connect does not report it to the key; see Users and Access > \
             Integrations",
        ));
        Ok(fields)
    }

    async fn tools(&self, profile: &str) -> Result<Vec<Tool>, String> {
        let session = self.session(profile).await?;
        let tools = session.tools().await.map_err(|err| err.to_string());
        session.close().await;
        tools
    }

    async fn call_tool(
        &self,
        profile: &str,
        tool: &str,
        arguments: JsonObject,
    ) -> Result<CallToolResult, String> {
        let session = self.session(profile).await?;
        let result = session
            .call(tool, arguments)
            .await
            .map_err(|err| err.to_string());
        session.close().await;
        result
    }

    fn reregister(&self, registration: &Registration) -> Result<String, String> {
        reregister(
            registration,
            &self.exe,
            self.codex_home.as_deref(),
            std::env::current_dir().ok().as_deref(),
            &mut SystemRunner,
        )
    }
}

/// Проверки ключа: что видно ключу в кабинете. Роль ключа App Store Connect не сообщает,
/// поэтому она видна только по тому, какие запросы проходят.
const ACCOUNT_PROBES: &[(&str, &str, &str)] = &[
    ("Apps", "/v1/apps?limit=1", "any role"),
    ("Users", "/v1/users?limit=1", "Admin role"),
    (
        "Certificates",
        "/v1/certificates?limit=1",
        "Admin or Developer role",
    ),
];

/// Ответ проверки: число записей или «нет доступа» с первой строкой ошибки.
fn probe_text(result: &CallToolResult, needs: &str) -> String {
    let text = result
        .content
        .iter()
        .find_map(|content| match content {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .unwrap_or_default();
    if result.is_error == Some(true) {
        let first = text.lines().next().unwrap_or("error");
        let first: String = first.chars().take(120).collect();
        return format!("no access (needs {needs}): {first}");
    }
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let count = match &value {
        Value::Object(map) => map.get("result").cloned().unwrap_or(Value::Null),
        other => other.clone(),
    };
    match count {
        Value::Number(n) => format!("{n} visible"),
        _ => "accessible".to_owned(),
    }
}

fn object(value: Value) -> JsonObject {
    match value {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    }
}

/// Исправляет запись: клиент запускает этот бинарник с [`Registration::repaired_args`],
/// остальное в записи не меняется. Codex правится на месте. Claude Code — через его CLI
/// (удалить и добавить), поэтому запись с окружением, область local и чужой проект — только
/// вручную: значения окружения сюда не попадают, а область зависит от каталога.
fn reregister(
    registration: &Registration,
    exe: &Path,
    codex_home: Option<&Path>,
    cwd: Option<&Path>,
    runner: &mut dyn CommandRunner,
) -> Result<String, String> {
    let name = &registration.name;
    let mut spec = ServerSpec::new(name, exe, &registration.serve.profile)
        .map_err(|err| format!("{err:#}"))?;
    spec.args = registration.repaired_args();
    let note = removed_note(registration);
    match registration.client {
        registrations::Client::ClaudeCode => {
            if !registration.env_names.is_empty() {
                return Err(format!(
                    "`{name}` sets environment variables ({}), and `claude mcp add` would lose \
                     them; in the Claude Code config ({}), set its arguments to `{}` by hand.{note}",
                    registration.env_names.join(", "),
                    registration.scope,
                    shell_join(spec.args.iter().map(String::as_str)),
                ));
            }
            let scope = match &registration.scope {
                registrations::Scope::User => Scope::User,
                registrations::Scope::Project(dir) if Some(dir.as_path()) == cwd => Scope::Project,
                registrations::Scope::Project(dir) => {
                    return Err(manual("project", dir, &spec) + &note);
                }
                registrations::Scope::Local(dir) => {
                    return Err(manual("local", dir, &spec) + &note);
                }
            };
            let mut ui = CaptureUi::default();
            let done = claude::register(runner, &mut ui, scope, &spec, true)
                .map_err(|err| format!("{err:#}"))?;
            if !done {
                return Err(ui
                    .lines
                    .last()
                    .cloned()
                    .unwrap_or_else(|| "not changed".into()));
            }
        }
        registrations::Client::Codex => {
            let home = codex_home.ok_or("cannot determine $CODEX_HOME")?;
            codex::repair(home, &spec).map_err(|err| format!("{err:#}"))?;
        }
    }
    Ok(format!(
        "{} now runs `{}` as `{name}`.{note} Restart the client to pick it up",
        registration.client.display_name(),
        spec.display(),
    ))
}

/// Какие настройки ушли из записи: в профиле их могло не быть.
fn removed_note(registration: &Registration) -> String {
    let flags = &registration.serve.removed;
    if flags.is_empty() {
        return String::new();
    }
    format!(
        " The entry had {}: profile `{}` may not have these settings, check them on tab 2 \
         (Settings).",
        removed::describe(flags),
        registration.serve.profile
    )
}

/// Что сделать с записью Claude Code, которую отсюда не изменить.
fn manual(scope: &str, dir: &Path, spec: &ServerSpec) -> String {
    let name = spec.name.as_str();
    let remove = ["claude", "mcp", "remove", "--scope", scope, name];
    let add = ["claude", "mcp", "add", "--scope", scope, name, "--"];
    format!(
        "`{name}` belongs to another place ({scope}: {}); run there: `{} && {} {}`.",
        dir.display(),
        shell_join(remove),
        shell_join(add),
        spec.display(),
    )
}

#[cfg(test)]
mod tests {
    use appstore_connect_api::PrivateKeyPem;
    use appstore_connect_api::auth::MemoryStore;
    use mcp_kit::registrations::parse_serve;
    use mcp_kit::{Limits, ProfileAccess};

    use super::*;
    use crate::cli::tools;
    use crate::clients::TEST_EXE;
    use crate::clients::claude::testing::{FakeRunner, exists, get_output};
    use crate::testing::generated_key_pem;

    fn adapter<'a>(dir: &Path, keys: &'a MemoryStore) -> AscAdapter<'a> {
        AscAdapter {
            repo: ProfileRepo::in_dir(dir.join("config")),
            keys,
            exe: PathBuf::from(TEST_EXE),
            codex_home: Some(dir.join("codex")),
        }
    }

    #[test]
    fn shows_profiles_without_the_key_and_saves_settings() {
        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryStore::new();
        let pem = generated_key_pem();
        keys.set("work", &PrivateKeyPem::parse(&pem).unwrap())
            .unwrap();
        let adapter = adapter(dir.path(), &keys);
        adapter
            .repo
            .upsert(
                "work",
                ProfileSettings {
                    key_id: Some("TESTKEY123".into()),
                    individual: true,
                    vendor_number: Some("80000001".into()),
                    client: Some("codex".into()),
                    allow_write: true,
                    ..ProfileSettings::default()
                },
            )
            .unwrap();
        adapter
            .repo
            .upsert("empty", ProfileSettings::default())
            .unwrap();

        let profiles = adapter.load_profiles().unwrap();
        assert_eq!(profiles.len(), 2);
        let work = profiles.iter().find(|p| p.name == "work").unwrap();
        assert_eq!(work.config.access.level, mcp_kit::AccessLevel::Write);
        let text = format!("{:?}", work.fields);
        assert!(text.contains("stored in the system keychain"), "{text}");
        assert!(text.contains("individual key"), "{text}");
        assert!(!text.contains("PRIVATE KEY"), "{text}");
        let empty = profiles.iter().find(|p| p.name == "empty").unwrap();
        assert!(format!("{:?}", empty.fields).contains("auth login --profile empty"));

        let config = ProfileConfig {
            access: ProfileAccess::new(
                mcp_kit::AccessLevel::Destructive,
                vec![dir.path().join("files")],
            ),
            toolsets: vec!["builds".into()],
            dynamic_toolsets: true,
            tools_file: vec![dir.path().join("project.toml")],
            limits: Limits {
                timeout: Some(30),
                max_response_bytes: Some(1000),
                log_level: Some("info".into()),
            },
        };
        adapter.save_config("work", &config).unwrap();
        let profiles = adapter.load_profiles().unwrap();
        let work = profiles.iter().find(|p| p.name == "work").unwrap();
        assert_eq!(work.config, config);
        // Данные учётной записи не тронуты.
        let saved = adapter.repo.get("work").unwrap().unwrap();
        assert_eq!(saved.key_id.as_deref(), Some("TESTKEY123"));
        assert!(saved.individual);
        assert_eq!(saved.vendor_number.as_deref(), Some("80000001"));
        assert_eq!(saved.client.as_deref(), Some("codex"));
    }

    #[test]
    fn settings_list_the_toolsets_of_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryStore::new();
        let spec = adapter(dir.path(), &keys).settings();
        assert_eq!(spec.toolsets.len(), available_toolsets().len());
        assert!(spec.toolsets.iter().all(|t| !t.description.is_empty()));
        assert!(spec.dynamic_toolsets && spec.grants.is_empty());
        // То же, что включит сервер без выбора в профиле.
        assert_eq!(
            spec.enabled_toolsets(&ProfileConfig::default()),
            appstore_connect_mcp_core::DEFAULT_TOOLSETS
        );
    }

    #[test]
    fn check_config_needs_neither_the_profile_nor_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryStore::new();
        let adapter = adapter(dir.path(), &keys);
        let project = dir.path().join("project.toml");
        std::fs::write(&project, tools::tests::SAMPLE).unwrap();
        let config = ProfileConfig {
            tools_file: vec![project],
            ..ProfileConfig::default()
        };
        adapter.check_config(&config).unwrap();
        // Имена проверяются вместе с `tools.toml` пользователя.
        std::fs::create_dir_all(dir.path().join("config")).unwrap();
        std::fs::write(tools::user_tools_file(&adapter.repo), tools::tests::SAMPLE).unwrap();
        let err = adapter.check_config(&config).unwrap_err();
        assert!(err.contains("defined more than once"), "{err}");
    }

    #[test]
    fn probe_results_are_short() {
        let ok = CallToolResult::success(vec![ContentBlock::text(
            r#"{"result": 7, "pagination": {}}"#,
        )]);
        assert_eq!(probe_text(&ok, "x"), "7 visible");
        let plain = CallToolResult::success(vec![ContentBlock::text("3")]);
        assert_eq!(probe_text(&plain, "x"), "3 visible");
        let err = CallToolResult::error(vec![ContentBlock::text(
            "App Store Connect returned 403 Forbidden\nmore",
        )]);
        assert_eq!(
            probe_text(&err, "Admin role"),
            "no access (needs Admin role): App Store Connect returned 403 Forbidden"
        );
    }

    fn registration(
        client: registrations::Client,
        scope: registrations::Scope,
        args: &[&str],
    ) -> Registration {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        Registration {
            client,
            scope,
            name: "asc-work".into(),
            command: PathBuf::from(TEST_EXE),
            serve: parse_serve(&args, None, DEFAULT_PROFILE),
            args,
            env_names: vec![],
            enabled: true,
        }
    }

    const OLD_ARGS: &[&str] = &[
        "serve",
        "--profile",
        "work",
        "--allow-write",
        "--toolsets",
        "apps",
    ];

    /// `reregister` без Codex, с текущим каталогом `/here`.
    fn reregister_claude(
        registration: &Registration,
        runner: &mut FakeRunner,
    ) -> Result<String, String> {
        let here = Some(Path::new("/here"));
        reregister(registration, Path::new(TEST_EXE), None, here, runner)
    }

    #[test]
    fn repairs_a_codex_entry_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("codex");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            codex::config_path(&home),
            format!(
                "[mcp_servers.asc-work]\ncommand = {TEST_EXE:?}\nargs = {OLD_ARGS:?}\n\
                 env = {{ RUST_LOG = \"info\" }}\nenabled = false\n"
            ),
        )
        .unwrap();
        let reg = registration(
            registrations::Client::Codex,
            registrations::Scope::User,
            OLD_ARGS,
        );
        let mut runner = FakeRunner::default();
        let exe = Path::new(TEST_EXE);
        let message = reregister(&reg, exe, Some(&home), None, &mut runner).unwrap();
        assert!(message.contains("Codex now runs"), "{message}");
        assert!(
            message.contains("`--allow-write`, `--toolsets apps`"),
            "{message}"
        );
        assert!(message.contains("tab 2 (Settings)"), "{message}");
        let config = std::fs::read_to_string(codex::config_path(&home)).unwrap();
        assert!(
            config.contains(r#"args = ["serve", "--profile", "work"]"#),
            "{config}"
        );
        assert!(config.contains("RUST_LOG"), "{config}");
        assert!(config.contains("enabled = false"), "{config}");

        // Нечего убирать из записи — нечего и перечислять.
        let reg = registration(
            registrations::Client::Codex,
            registrations::Scope::User,
            &["serve", "--profile", "work"],
        );
        let message = reregister(&reg, exe, Some(&home), None, &mut runner).unwrap();
        assert!(!message.contains("tab 2"), "{message}");
        assert!(reregister(&reg, exe, None, None, &mut runner).is_err());
        assert!(runner.calls.is_empty());
    }

    #[test]
    fn repairs_claude_entries_of_the_user_and_of_this_project() {
        for (scope, expected) in [
            (registrations::Scope::User, Scope::User),
            (
                registrations::Scope::Project(PathBuf::from("/here")),
                Scope::Project,
            ),
        ] {
            let reg = registration(registrations::Client::ClaudeCode, scope, OLD_ARGS);
            let mut runner = FakeRunner {
                results: [exists(), get_output(TEST_EXE, "work")].into(),
                ..Default::default()
            };
            let message = reregister_claude(&reg, &mut runner).unwrap();
            assert!(message.contains("`--toolsets apps`"), "{message}");
            let spec = ServerSpec::new("asc-work", Path::new(TEST_EXE), "work").unwrap();
            assert_eq!(spec.args, reg.repaired_args());
            assert_eq!(
                runner.calls,
                [
                    claude::add_args(expected, &spec),
                    claude::get_args("asc-work"),
                    claude::remove_args(expected, "asc-work"),
                    claude::add_args(expected, &spec),
                ]
            );
        }
    }

    #[test]
    fn entries_that_cannot_be_changed_here_are_explained() {
        let mut runner = FakeRunner::default();
        let claude = registrations::Client::ClaudeCode;
        let there = || PathBuf::from("/elsewhere");
        for (scope, name) in [
            (registrations::Scope::Project(there()), "project"),
            (registrations::Scope::Local(there()), "local"),
        ] {
            let reg = registration(claude, scope, OLD_ARGS);
            let err = reregister_claude(&reg, &mut runner).unwrap_err();
            assert!(err.contains("/elsewhere"), "{err}");
            assert!(
                err.contains(&format!("claude mcp add --scope {name} asc-work -- ")),
                "{err}"
            );
            assert!(err.contains("serve --profile work`"), "{err}");
            assert!(err.contains("`--allow-write`"), "{err}");
        }

        // Окружение записи `claude mcp add` потерял бы.
        let mut reg = registration(claude, registrations::Scope::User, OLD_ARGS);
        reg.env_names = vec!["APPSTORE_CONNECT_MCP_CONFIG_DIR".into()];
        let err = reregister_claude(&reg, &mut runner).unwrap_err();
        assert!(err.contains("APPSTORE_CONNECT_MCP_CONFIG_DIR"), "{err}");
        assert!(err.contains("`serve --profile work`"), "{err}");

        assert!(runner.calls.is_empty());
    }
}
