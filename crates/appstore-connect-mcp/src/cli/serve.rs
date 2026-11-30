//! `appstore-connect-mcp serve` — запуск MCP-сервера через stdio.
//!
//! Параметр один — профиль. Всё остальное — настройки профиля, которые меняет
//! `appstore-connect-mcp ui`: права (на macOS действуют не шире одобренных владельцем,
//! [`mcp_kit::approval`]), наборы, файлы пользовательских инструментов, пределы и логи.
//! Флагов для них нет, прежние распознаёт [`mcp_kit::removed`] ещё до этого модуля.
//!
//! Пользовательские инструменты — из `tools.toml` рядом с `profiles.toml` и из файлов,
//! перечисленных в профиле ([`crate::cli::tools`]); фильтры `jq` выполняются в дочернем
//! процессе этого бинарника ([`crate::cli::jq_worker`]).
//!
//! stdout занят протоколом MCP, всё остальное (логи, ошибки запуска) — только в stderr.
//! Ошибка запуска (нет ключа, хранилище недоступно, неизвестный набор) возвращается до
//! начала протокола: в stdout ничего не пишется, код выхода ненулевой.
//!
//! Ключ — только из системного хранилища по профилю; JWT выпускается лениво, при первом
//! запросе к API, поэтому запуск и `initialize`/`tools/list` обходятся без сети.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, anyhow};
use appstore_connect_api::auth::{KeyStore, KeyringStore, KeyringVault};
use appstore_connect_api::executor::ClientConfig;
use appstore_connect_api::external::ExternalClient;
use appstore_connect_api::jwt::JwtTokens;
use appstore_connect_api::{AccessLevel, executor::ApiClient};
use appstore_connect_mcp_core::composite::SecretVault;
use appstore_connect_mcp_core::server::PROCESSING_INPUT_LIMIT;
use appstore_connect_mcp_core::{
    AppStoreServer, FilePolicy, ServerOptions, Services, ToolRegistry, normalize_toolsets,
};
use clap::Args;
use mcp_kit::ProfileConfig;
use mcp_kit::approval::{self, ApprovalStore};
use rmcp::ServiceExt;
use rmcp::transport::stdio;
use tracing_subscriber::EnvFilter;

use super::ProfileArg;
use crate::cli::{jq_worker, tools};
use crate::clients::EXE_STEM;
use crate::profiles::{ProfileRepo, ProfileSettings, load_api_key};

/// Минимальный таймаут попытки для адресов загрузки и скачивания файлов, секунды.
pub const MIN_TRANSFER_TIMEOUT_SECS: u64 = 300;
/// Уровень логов в stderr, если не задан ни в профиле, ни в `RUST_LOG`.
pub const DEFAULT_LOG_LEVEL: &str = "warn";

#[derive(Debug, Clone, Args)]
#[command(after_help = "\
Settings: everything except the profile name is a setting of the profile and is changed in \
`appstore-connect-mcp ui`: the access, the toolsets, the custom tools files, the request \
timeout, the response limit and the log level. Restart the MCP client to use the new settings. \
`appstore-connect-mcp auth status` shows the settings in effect.

Access: a new profile is read-only. On macOS, access above read-only takes effect only after \
the owner approved it on this Mac (`appstore-connect-mcp ui` asks for Touch ID or the macOS \
password); without the approval the server runs read-only and says so in stderr. Tools above \
the access level are not registered at all: calling them explains what the user can change.

Toolsets: without a choice in the profile, the toolsets are apps, versions-review, builds and \
testflight; `appstore-connect-mcp toolsets` lists all of them with tool counts. With dynamic \
toolsets (on for new profiles) the server starts with only `api_search`, `api_request`, \
`list_toolsets`, `enable_toolset` and `disable_toolset`, plus the toolsets chosen in the \
profile and the custom tools; the agent enables toolsets on demand and the client is notified \
that the tool list changed.

Response filter: operation tools with a JSON response, composite tools, custom tools and \
`api_request` accept an optional `jq` argument (jaq dialect) applied to the JSON response; the \
response limit then applies to the filtered result. Filters run in a child process without \
environment, files or network, with a timeout.

Custom tools: tools defined in tools.toml next to profiles.toml \
(~/.config/appstore-connect-mcp/tools.toml) are registered when the file exists; files from \
other places (for example, a project repository) only when they are added to the profile. A \
custom tool calls one API operation with fixed arguments and an optional `jq` filter, and has \
the access level of that operation. Check the files with `appstore-connect-mcp tools check`.

API key: read only from the profile (the .p8 key from the system keychain, Key ID and Issuer \
ID from profiles.toml); store it with `appstore-connect-mcp auth login`. The key is never read \
from environment variables or command-line arguments. Short-lived JWTs are signed on the \
first API request, so starting the server needs no network.

Responses: tools return the JSON:API response of App Store Connect. When there is a next page \
or a total count, the response is wrapped as {\"result\", \"pagination\": {\"next\", \"total\", \
\"limit\"}}; when the hourly request quota is almost used up, \"rate_limit\" is added.

Local files: file arguments of tools (`save_to` for reports, files of upload tools) must be \
inside the server's working directory (unless it is the filesystem root or the home \
directory), the system temp directory, or a directory allowed by the profile. The temp \
directory is allowed for scratch files and downloads; other programs share it, so keep nothing \
private there. Paths are checked after resolving `..` and symbolic links: a link that leads \
outside these directories is rejected, and existing files are never overwritten.

Logs go to stderr only (stdout carries the MCP protocol). The level comes from the profile, \
otherwise from RUST_LOG, otherwise `warn`.")]
pub struct ServeArgs {
    #[command(flatten)]
    pub profile: ProfileArg,
}

pub async fn run(args: ServeArgs) -> anyhow::Result<()> {
    let setup = Setup::start(&args.profile.profile, Caller::Agent)?;
    tracing::info!(
        profile = %setup.options.profile.as_deref().unwrap_or_default(),
        access = ?setup.options.max_access,
        toolsets = ?setup.options.toolsets,
        dynamic_toolsets = setup.options.dynamic_toolsets,
        custom_tools = setup.options.custom_tools.len(),
        roots = %setup.files.describe_roots(),
        "запуск MCP-сервера App Store Connect"
    );
    let server = setup.server()?;
    let running = server
        .serve(stdio())
        .await
        .context("MCP initialization over stdio failed")?;
    running.waiting().await.context("MCP server task failed")?;
    Ok(())
}

/// Фильтр логов: из настроек профиля, иначе `RUST_LOG`, иначе [`DEFAULT_LOG_LEVEL`].
fn log_filter(level: Option<&str>) -> anyhow::Result<EnvFilter> {
    match level {
        Some(level) => {
            EnvFilter::try_new(level).map_err(|err| anyhow!("invalid log level `{level}`: {err}"))
        }
        None => {
            Ok(EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_LEVEL)))
        }
    }
}

/// Логи — только в stderr: stdout занят протоколом MCP.
fn init_logging(level: Option<&str>) -> anyhow::Result<()> {
    // Повторная инициализация (тесты) не ошибка: остаётся первый подписчик.
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(log_filter(level)?)
        .try_init();
    Ok(())
}

/// Настройки ядра по настройкам профиля с уровнем доступа `level`. Здесь все проверки, от
/// которых зависит запуск, кроме прав и ключа: файл профилей могли изменить руками.
pub fn server_options(
    config: &ProfileConfig,
    level: mcp_kit::AccessLevel,
    repo: &ProfileRepo,
) -> anyhow::Result<ServerOptions> {
    config.validate().map_err(|err| anyhow!(err))?;
    log_filter(config.limits.log_level.as_deref())?;
    Ok(ServerOptions {
        max_access: api_level(level),
        toolsets: selected_toolsets(&config.toolsets)?,
        dynamic_toolsets: config.dynamic_toolsets,
        custom_tools: tools::load(Some(&tools::user_tools_file(repo)), &config.tools_file)?,
        local_files: true,
        ..ServerOptions::default()
    })
}

/// Наборы профиля; ничего не выбрано — наборы по умолчанию (`None`).
fn selected_toolsets(toolsets: &[String]) -> anyhow::Result<Option<Vec<String>>> {
    let toolsets = normalize_toolsets(toolsets).map_err(|err| anyhow!(err))?;
    Ok((!toolsets.is_empty()).then_some(toolsets))
}

/// Проверяет настройки так же, как запуск сервера. Без ключа, сети и одобрения прав.
pub fn check_config(config: &ProfileConfig, repo: &ProfileRepo) -> anyhow::Result<()> {
    let access = config.access.canonicalized()?;
    FilePolicy::new(&access.allow_path).map_err(|err| anyhow!(err))?;
    let options = server_options(config, access.level, repo)?;
    ToolRegistry::new(&options).map_err(|err| anyhow!(err))?;
    Ok(())
}

/// Кто вызывает инструменты: от этого зависят наборы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// MCP-клиент (`serve`): наборы как в профиле, в том числе по запросу.
    Agent,
    /// Человек (`call`, `ui`): включать наборы по запросу некому
    /// ([`ProfileConfig::console_toolsets`]).
    Console,
}

/// Всё, что нужно для запуска сервера: настройки ядра, политика файлов, клиенты и хранилище
/// секретов.
pub struct Setup {
    pub options: ServerOptions,
    pub files: FilePolicy,
    pub config: ClientConfig,
    pub transfer_timeout: Duration,
    pub vault: Arc<dyn SecretVault>,
    /// Предупреждение для stderr: права профиля урезаны до одобренных (macOS).
    pub warning: Option<String>,
}

impl Setup {
    /// Начало `serve` и `call`: настройки профиля, логи по ним, сборка сервера и
    /// предупреждение об урезанных правах в stderr.
    pub fn start(profile: &str, caller: Caller) -> anyhow::Result<Self> {
        let repo = ProfileRepo::open_default()?;
        let settings = repo.settings(profile)?;
        init_logging(settings.log_level.as_deref()).with_context(|| settings_error(profile))?;
        let approvals = approval::platform_store(EXE_STEM);
        let setup = Self::load(
            profile,
            &settings,
            caller,
            &KeyringStore,
            &repo,
            approvals.as_deref(),
        )?;
        if let Some(warning) = &setup.warning {
            eprintln!("{EXE_STEM}: {warning}");
        }
        Ok(setup)
    }

    /// Собирает настройки сервера по настройкам профиля; ключ — из `store`, одобренные
    /// права — из `approvals` (`None` — платформа без одобрения).
    pub fn load(
        profile: &str,
        settings: &ProfileSettings,
        caller: Caller,
        store: &dyn KeyStore,
        repo: &ProfileRepo,
        approvals: Option<&dyn ApprovalStore>,
    ) -> anyhow::Result<Self> {
        let config = settings.config();
        let verified = approval::verify(approvals, profile, &config.access)
            .with_context(|| settings_error(profile))?;
        let mut options = server_options(&config, verified.effective.level, repo)
            .with_context(|| settings_error(profile))?;
        let files = FilePolicy::with_defaults(&verified.effective.allow_path)
            .map_err(|err| anyhow!(err))
            .with_context(|| settings_error(profile))?;
        if caller == Caller::Console {
            options.toolsets = selected_toolsets(&config.console_toolsets())?;
            options.dynamic_toolsets = false;
        }
        options.profile = Some(profile.to_owned());
        options.vendor_number = settings.vendor_number.clone();
        options.jq = jq_worker::current_runner();
        let key = load_api_key(store, profile, settings)
            .with_context(|| format!("cannot load profile `{profile}`"))?;
        // Ключ уходит в источник JWT; токен выпускается при первом запросе.
        let tokens = Arc::new(JwtTokens::new(key));
        let mut client = ClientConfig::new(Some(tokens))
            .map_err(|err| anyhow!("cannot configure the App Store Connect API client: {err}"))?;
        let timeout = config.limits.timeout_secs();
        client.timeout = Duration::from_secs(timeout);
        client.max_response_bytes = config.limits.response_bytes();
        Ok(Self {
            options,
            files,
            config: client,
            transfer_timeout: Duration::from_secs(timeout.max(MIN_TRANSFER_TIMEOUT_SECS)),
            vault: Arc::new(KeyringVault::new(profile)),
            warning: verified.warning(EXE_STEM, profile),
        })
    }

    pub fn server(self) -> anyhow::Result<AppStoreServer> {
        let api = ApiClient::new(self.config)
            .map_err(|err| anyhow!("cannot create the App Store Connect API client: {err}"))?;
        let external = ExternalClient::new(self.transfer_timeout, PROCESSING_INPUT_LIMIT)
            .map_err(|err| anyhow!("cannot create the HTTP client for file transfers: {err}"))?;
        AppStoreServer::new(
            Services {
                api,
                external,
                vault: self.vault,
            },
            self.options,
            self.files,
        )
        .map_err(|err| anyhow!(err))
    }
}

/// Что делать, если сервер не запускается из-за настроек профиля.
fn settings_error(profile: &str) -> String {
    format!(
        "the server cannot start with the settings of profile `{profile}`; check them in \
         `{EXE_STEM} ui`"
    )
}

/// Уровень доступа ядра по уровню из mcp-kit.
pub fn api_level(level: mcp_kit::AccessLevel) -> AccessLevel {
    match level {
        mcp_kit::AccessLevel::Read => AccessLevel::Read,
        mcp_kit::AccessLevel::Write => AccessLevel::Write,
        mcp_kit::AccessLevel::Destructive => AccessLevel::Destructive,
    }
}

#[cfg(test)]
mod tests {
    use appstore_connect_api::PrivateKeyPem;
    use appstore_connect_api::auth::MemoryStore;
    use appstore_connect_mcp_core::composite::testing::MemoryVault;
    use clap::Parser;
    use mcp_kit::ProfileAccess;
    use mcp_kit::approval::testing::MemoryStore as MemoryApprovals;
    use mcp_kit::settings::{ALL_TOOLSETS, DEFAULT_MAX_RESPONSE_BYTES, DEFAULT_TIMEOUT_SECS};
    use rmcp::model::CallToolRequestParams;
    use serde_json::json;
    use wiremock::matchers::{header_regex, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::testing::generated_key_pem;

    const ISSUER: &str = "01234567-89ab-cdef-0123-456789abcdef";

    #[derive(Debug, Parser)]
    struct Wrapper {
        #[command(flatten)]
        serve: ServeArgs,
    }

    fn settings(write: bool, destructive: bool, toolsets: &[&str]) -> ProfileSettings {
        ProfileSettings {
            key_id: Some("TESTKEY123".into()),
            issuer_id: Some(ISSUER.into()),
            allow_write: write,
            allow_destructive: destructive,
            toolsets: toolsets.iter().map(|s| s.to_string()).collect(),
            ..ProfileSettings::default()
        }
    }

    /// Временный каталог профилей и хранилище в памяти с ключом профиля `ci`: настоящий
    /// keychain не трогаем.
    struct Fixture {
        dir: tempfile::TempDir,
        repo: ProfileRepo,
        store: MemoryStore,
    }

    impl Fixture {
        fn without_key() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let repo = ProfileRepo::in_dir(dir.path().join("config"));
            Self {
                dir,
                repo,
                store: MemoryStore::new(),
            }
        }

        fn new() -> Self {
            let fixture = Self::without_key();
            fixture
                .store
                .set("ci", &PrivateKeyPem::parse(&generated_key_pem()).unwrap())
                .unwrap();
            fixture
        }

        fn load(
            &self,
            settings: &ProfileSettings,
            caller: Caller,
            approvals: Option<&dyn ApprovalStore>,
        ) -> anyhow::Result<Setup> {
            Setup::load("ci", settings, caller, &self.store, &self.repo, approvals)
        }

        fn options(&self, settings: &ProfileSettings) -> ServerOptions {
            self.load(settings, Caller::Agent, None).unwrap().options
        }

        /// Ошибка запуска; `check_config` находит её же.
        fn error(&self, settings: &ProfileSettings) -> String {
            let error = self.load(settings, Caller::Agent, None).err().unwrap();
            let checked = check_config(&settings.config(), &self.repo).unwrap_err();
            let text = format!("{error:#}");
            assert!(
                text.contains(&format!("{checked:#}")),
                "{text} / {checked:#}"
            );
            assert!(text.contains("`appstore-connect-mcp ui`"), "{text}");
            text
        }
    }

    #[test]
    fn serve_takes_only_the_profile() {
        let parse = |args: &[&str]| {
            Wrapper::try_parse_from(std::iter::once("serve").chain(args.iter().copied()))
        };
        let args = parse(&["--profile", "ci"]).unwrap().serve;
        assert_eq!(args.profile.profile, "ci");
        for args in [
            &["--allow-write"][..],
            &["--toolsets", "apps"],
            &["--timeout", "5"],
            &["--status"],
            &["--http-config", "http.toml"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn defaults() {
        let fx = Fixture::new();
        let setup = fx
            .load(&settings(false, false, &[]), Caller::Agent, None)
            .unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Read);
        assert_eq!(setup.options.toolsets, None);
        assert!(!setup.options.dynamic_toolsets);
        assert!(setup.options.local_files);
        assert_eq!(setup.options.profile.as_deref(), Some("ci"));
        assert_eq!(
            setup.config.timeout,
            Duration::from_secs(DEFAULT_TIMEOUT_SECS)
        );
        assert_eq!(setup.config.max_response_bytes, DEFAULT_MAX_RESPONSE_BYTES);
        assert_eq!(
            setup.transfer_timeout,
            Duration::from_secs(MIN_TRANSFER_TIMEOUT_SECS)
        );
        assert_eq!(setup.warning, None);
    }

    #[test]
    fn everything_comes_from_the_profile() {
        let fx = Fixture::new();
        let root = fx.dir.path().canonicalize().unwrap();
        let project = root.join("project.toml");
        std::fs::write(&project, tools::tests::SAMPLE).unwrap();
        let saved = ProfileSettings {
            allow_path: vec![root.clone()],
            dynamic_toolsets: true,
            tools_file: vec![project],
            timeout: Some(900),
            max_response_bytes: Some(1000),
            log_level: Some("info".into()),
            vendor_number: Some("80000001".into()),
            ..settings(true, true, &["analytics-reports", "builds"])
        };
        check_config(&saved.config(), &fx.repo).unwrap();
        let setup = fx.load(&saved, Caller::Agent, None).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Destructive);
        assert_eq!(
            setup.options.toolsets,
            Some(vec!["analytics-reports".to_owned(), "builds".to_owned()])
        );
        assert!(setup.options.dynamic_toolsets);
        assert_eq!(setup.options.custom_tools.len(), 2);
        assert_eq!(setup.options.vendor_number.as_deref(), Some("80000001"));
        assert!(setup.files.roots().contains(&root));
        assert_eq!(setup.config.timeout, Duration::from_secs(900));
        assert_eq!(setup.config.max_response_bytes, 1000);
        assert_eq!(setup.transfer_timeout, Duration::from_secs(900));

        let all = fx.options(&settings(false, false, &[ALL_TOOLSETS]));
        assert_eq!(
            all.toolsets.unwrap().len(),
            appstore_connect_api::spec::toolsets().len()
        );
    }

    #[test]
    fn console_enables_the_toolsets_the_agent_could_enable() {
        let fx = Fixture::new();
        let dynamic = ProfileSettings {
            dynamic_toolsets: true,
            ..settings(false, false, &["builds"])
        };
        let options = fx.load(&dynamic, Caller::Console, None).unwrap().options;
        assert!(!options.dynamic_toolsets);
        assert_eq!(
            options.toolsets.unwrap().len(),
            appstore_connect_api::spec::toolsets().len()
        );

        let chosen = settings(false, false, &["builds"]);
        let options = fx.load(&chosen, Caller::Console, None).unwrap().options;
        assert_eq!(options.toolsets, Some(vec!["builds".to_owned()]));
        let default = settings(false, false, &[]);
        let options = fx.load(&default, Caller::Console, None).unwrap().options;
        assert_eq!(options.toolsets, None);

        // Неизвестный набор — ошибка и здесь, хотя в консоли включены все.
        let broken = ProfileSettings {
            dynamic_toolsets: true,
            ..settings(false, false, &["nope"])
        };
        assert!(fx.load(&broken, Caller::Console, None).is_err());
    }

    #[test]
    fn broken_settings_stop_the_server_and_fail_the_check() {
        let fx = Fixture::new();
        let base = settings(false, false, &[]);
        let missing = fx.dir.path().join("missing");
        let bad_tools = fx.dir.path().join("project.toml");
        std::fs::write(&bad_tools, "[[tools]]\nname = \"x\"\n").unwrap();
        for (broken, expected) in [
            (settings(false, false, &["nope"]), "unknown toolset `nope`"),
            (
                ProfileSettings {
                    timeout: Some(0),
                    ..base.clone()
                },
                "`timeout` must be greater than 0",
            ),
            (
                ProfileSettings {
                    max_response_bytes: Some(0),
                    ..base.clone()
                },
                "`max_response_bytes` must be greater than 0",
            ),
            (
                ProfileSettings {
                    log_level: Some("a=b=c".into()),
                    ..base.clone()
                },
                "invalid log level `a=b=c`",
            ),
            (
                ProfileSettings {
                    tools_file: vec!["tools.toml".into()],
                    ..base.clone()
                },
                "must be an absolute path",
            ),
            (
                ProfileSettings {
                    tools_file: vec![missing.clone()],
                    ..base.clone()
                },
                "cannot read the custom tools file",
            ),
            (
                ProfileSettings {
                    tools_file: vec![bad_tools],
                    ..base.clone()
                },
                "project.toml",
            ),
            (
                ProfileSettings {
                    allow_path: vec!["files".into()],
                    ..base.clone()
                },
                "must be an absolute path",
            ),
            (
                ProfileSettings {
                    allow_path: vec![missing],
                    ..base.clone()
                },
                "is not accessible",
            ),
        ] {
            let text = fx.error(&broken);
            assert!(text.contains(expected), "{expected}: {text}");
        }
        // Битый `tools.toml` пользователя — тоже ошибка.
        std::fs::create_dir_all(fx.dir.path().join("config")).unwrap();
        std::fs::write(tools::user_tools_file(&fx.repo), "[[tools]\n").unwrap();
        let text = fx.error(&base);
        assert!(text.contains("invalid tools file"), "{text}");
    }

    #[test]
    fn unapproved_access_runs_read_only_with_a_warning() {
        let fx = Fixture::new();
        let root = fx.dir.path().canonicalize().unwrap();
        let saved = ProfileSettings {
            allow_path: vec![root.clone()],
            ..settings(true, true, &[])
        };
        let approvals = MemoryApprovals::default();
        for caller in [Caller::Agent, Caller::Console] {
            let setup = fx.load(&saved, caller, Some(&approvals)).unwrap();
            assert_eq!(setup.options.max_access, AccessLevel::Read);
            assert!(!setup.files.roots().contains(&root));
            let warning = setup.warning.unwrap();
            assert!(warning.contains("not approved on this Mac"), "{warning}");
            assert!(warning.contains("appstore-connect-mcp ui"), "{warning}");
        }

        approvals
            .save(
                "ci",
                &ProfileAccess::new(mcp_kit::AccessLevel::Write, vec![]),
            )
            .unwrap();
        let setup = fx.load(&saved, Caller::Agent, Some(&approvals)).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Write);
        assert!(!setup.files.roots().contains(&root));
        assert!(setup.warning.unwrap().contains("only `write` is approved"));
    }

    #[test]
    fn setup_requires_key_and_ids() {
        let fx = Fixture::without_key();
        let err = fx
            .load(&settings(false, false, &[]), Caller::Agent, None)
            .err()
            .unwrap();
        let text = format!("{err:#}");
        assert!(text.contains("auth login --profile ci"), "{text}");

        let fx = Fixture::new();
        let no_key_id = ProfileSettings {
            key_id: None,
            ..settings(false, false, &[])
        };
        let err = fx.load(&no_key_id, Caller::Agent, None).err().unwrap();
        assert!(format!("{err:#}").contains("no Key ID"), "{err:#}");
    }

    #[tokio::test]
    async fn serves_tools_from_profile() {
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps"))
            .and(header_regex(
                "authorization",
                r"^Bearer eyJ[\w-]+\.[\w-]+\.[\w-]+$",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{"type": "apps", "id": "1", "attributes": {"name": "Demo"}}],
                "links": {"self": "x"}
            })))
            .expect(1)
            .mount(&api)
            .await;

        let fx = Fixture::new();
        let mut setup = fx
            .load(&settings(false, false, &[]), Caller::Agent, None)
            .unwrap();
        setup.config.base_url = api.uri().parse().unwrap();
        setup.vault = Arc::new(MemoryVault::default());
        let server = setup.server().unwrap();

        let (server_io, client_io) = tokio::io::duplex(1024 * 1024);
        let handle = tokio::spawn(async move {
            let running = server.serve(server_io).await.unwrap();
            let _ = running.waiting().await;
        });
        let client = ().serve(client_io).await.unwrap();

        let info = client.peer_info().unwrap();
        let instructions = info.instructions.as_deref().unwrap();
        assert!(
            instructions.contains("auth login --profile ci"),
            "{instructions}"
        );
        let tools = client.list_all_tools().await.unwrap();
        assert!(tools.iter().any(|t| t.name == "list_apps"));
        assert!(
            tools
                .iter()
                .all(|t| t.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true))
        );

        let result = client
            .call_tool(
                CallToolRequestParams::new("list_apps").with_arguments(
                    json!({"fields.apps": ["name"]})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false), "{result:?}");

        client.cancel().await.unwrap();
        handle.await.unwrap();
    }
}
