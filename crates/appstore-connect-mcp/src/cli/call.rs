//! `appstore-connect-mcp call` — вызов инструментов сервера из консоли.
//!
//! Сервер собирается так же, как в `serve` (настройки профиля, права не шире одобренных на
//! macOS), и вызывается MCP-клиентом в этом же процессе ([`mcp_kit::call`]): проверка
//! аргументов, уровни доступа и вырезание секретов те же, что у агента. Если в профиле
//! наборы включаются по запросу, доступны все наборы, иначе — наборы профиля.

use std::process::ExitCode;

use anyhow::anyhow;
use clap::Args;
use mcp_kit::call::{self, CallArgs, Session, TerminalIo};

use super::ProfileArg;
use crate::cli::serve::{Caller, Setup};

const CALL_HELP: &str = "\
Without TOOL, lists the tools the profile can use, with their access level. With --schema, \
prints the input schema of TOOL. Otherwise calls TOOL and prints its result; the exit code is \
1 when the tool returns an error.

Arguments: `name=value` takes the type from the tool's schema (numbers, booleans, JSON arrays \
and objects; a comma-separated list for an array of strings), `name:=JSON` is always JSON, and \
--args takes all arguments as one JSON object (`-` reads it from stdin). Options go before the \
first tool argument: everything after it is passed to the tool. Examples:
  appstore-connect-mcp call list_apps fields.apps=name,bundleId limit=5
  appstore-connect-mcp call --schema list_apps
  appstore-connect-mcp call api_request path=/v1/apps jq='[.data[].attributes.name]'

Settings: the same as for `serve`, from the profile; change them with `appstore-connect-mcp \
ui`. With dynamic toolsets in the profile, every toolset is enabled. Destructive tools ask for \
confirmation unless --yes is given.";

#[derive(Debug, Clone, Args)]
#[command(after_help = CALL_HELP)]
pub struct CallCommand {
    #[command(flatten)]
    pub profile: ProfileArg,
    #[command(flatten)]
    pub call: CallArgs,
}

pub async fn run(args: CallCommand) -> anyhow::Result<ExitCode> {
    let setup = Setup::start(&args.profile.profile, Caller::Console)?;
    let outcome = call_with(setup, &args.call, &mut TerminalIo::default()).await?;
    Ok(ExitCode::from(outcome.exit_code()))
}

/// Собирает сервер из `setup` и выполняет `call`. Отдельно от [`run`] для тестов.
pub async fn call_with(
    setup: Setup,
    args: &CallArgs,
    io: &mut dyn call::CallIo,
) -> anyhow::Result<call::CallOutcome> {
    let session = Session::start(setup.server()?)
        .await
        .map_err(|err| anyhow!(err))?;
    let outcome = call::run(&session, args, io).await;
    session.close().await;
    outcome.map_err(|err| anyhow!(err))
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};
    use std::sync::Arc;

    use appstore_connect_api::PrivateKeyPem;
    use appstore_connect_api::auth::{KeyStore, MemoryStore};
    use appstore_connect_mcp_core::composite::testing::MemoryVault;
    use clap::Parser;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::profiles::{ProfileRepo, ProfileSettings};
    use crate::testing::generated_key_pem;

    #[derive(Debug, Parser)]
    struct Wrapper {
        #[command(flatten)]
        call: CallCommand,
    }

    fn parse(args: &[&str]) -> CallCommand {
        let mut argv = vec!["call"];
        argv.extend_from_slice(args);
        Wrapper::try_parse_from(argv).unwrap().call
    }

    #[derive(Default)]
    struct BufferIo {
        out: Vec<u8>,
        confirm: bool,
        asked: Vec<String>,
    }

    impl call::CallIo for BufferIo {
        fn out(&mut self) -> &mut dyn Write {
            &mut self.out
        }
        fn read_stdin(&mut self) -> io::Result<String> {
            Ok(String::new())
        }
        fn confirm(&mut self, question: &str) -> io::Result<bool> {
            self.asked.push(question.to_owned());
            Ok(self.confirm)
        }
    }

    async fn load_setup(
        args: &CallCommand,
        settings: ProfileSettings,
        api: &MockServer,
    ) -> (tempfile::TempDir, Setup) {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path().join("config"));
        let store = MemoryStore::new();
        store
            .set("ci", &PrivateKeyPem::parse(&generated_key_pem()).unwrap())
            .unwrap();
        let profile = &args.profile.profile;
        let mut setup =
            Setup::load(profile, &settings, Caller::Console, &store, &repo, None).unwrap();
        setup.config.base_url = api.uri().parse().unwrap();
        setup.vault = Arc::new(MemoryVault::default());
        (dir, setup)
    }

    fn settings(write: bool, destructive: bool) -> ProfileSettings {
        ProfileSettings {
            key_id: Some("TESTKEY123".into()),
            issuer_id: Some("01234567-89ab-cdef-0123-456789abcdef".into()),
            allow_write: write,
            allow_destructive: destructive,
            // С наборами по запросу в консоли доступны все.
            dynamic_toolsets: true,
            ..ProfileSettings::default()
        }
    }

    #[test]
    fn options_go_before_tool_arguments() {
        let args = parse(&[
            "--profile",
            "ci",
            "list_apps",
            "--raw",
            "fields.apps=name,bundleId",
            "limit=5",
            "--yes",
        ]);
        assert_eq!(args.profile.profile, "ci");
        assert_eq!(args.call.tool.as_deref(), Some("list_apps"));
        assert!(args.call.raw && !args.call.yes);
        assert_eq!(
            args.call.params,
            ["fields.apps=name,bundleId", "limit=5", "--yes"]
        );
        for removed in ["--allow-write", "--timeout=5", "--toolsets=apps"] {
            assert!(Wrapper::try_parse_from(["call", removed, "list_apps"]).is_err());
        }
    }

    #[tokio::test]
    async fn lists_and_calls_tools_within_the_profile_access() {
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps"))
            .and(query_param("limit", "5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{"type": "apps", "id": "1", "attributes": {"name": "Demo"}}],
                "links": {"self": "x"}
            })))
            .expect(1)
            .mount(&api)
            .await;

        let args = parse(&["--profile", "ci"]);
        let (_dir, setup) = load_setup(&args, settings(false, false), &api).await;
        let mut io = BufferIo::default();
        let outcome = call_with(setup, &args.call, &mut io).await.unwrap();
        assert_eq!(outcome.exit_code(), 0);
        let list = String::from_utf8(io.out).unwrap();
        assert!(list.contains("list_apps"), "{list}");
        // Все наборы, но только чтение: инструментов записи нет.
        assert!(list.contains("list_users"), "{list}");
        assert!(!list.contains("create_bundle_id"), "{list}");
        assert!(!list.contains("enable_toolset"), "{list}");

        let args = parse(&["--profile", "ci", "list_apps", "limit=5"]);
        let (_dir, setup) = load_setup(&args, settings(false, false), &api).await;
        let mut io = BufferIo::default();
        call_with(setup, &args.call, &mut io).await.unwrap();
        let out = String::from_utf8(io.out).unwrap();
        assert!(out.contains("Demo"), "{out}");
    }

    #[tokio::test]
    async fn destructive_tools_ask_first() {
        let api = MockServer::start().await;
        let args = parse(&["--profile", "ci", "delete_bundle_id", "id=X"]);
        let (_dir, setup) = load_setup(&args, settings(true, true), &api).await;
        let mut io = BufferIo::default();
        let err = call_with(setup, &args.call, &mut io).await.unwrap_err();
        assert!(err.to_string().contains("delete_bundle_id"), "{err}");
        assert_eq!(io.asked.len(), 1);
        assert!(api.received_requests().await.unwrap().is_empty());
    }
}
