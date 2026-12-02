//! Codex: запись `[mcp_servers.<имя>]` в `$CODEX_HOME/config.toml`.
//!
//! Файл правится через `toml_edit`, чтобы сохранить комментарии, форматирование и чужие записи.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use toml_edit::{Array, DocumentMut, Item, Table, TableLike, Value};

use super::{Existing, ServerSpec, is_own_command};
use crate::ui::Ui;

/// Переменная окружения Codex с каталогом его конфигурации.
pub const CODEX_HOME_ENV: &str = "CODEX_HOME";

/// Каталог конфигурации Codex: `$CODEX_HOME`, иначе `~/.codex`.
pub fn codex_home(env_value: Option<OsString>, home: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    if let Some(dir) = env_value.filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    home.map(|home| home.join(".codex"))
        .context("cannot determine the home directory; set CODEX_HOME")
}

/// Каталог конфигурации Codex текущего пользователя.
pub fn default_codex_home() -> anyhow::Result<PathBuf> {
    codex_home(std::env::var_os(CODEX_HOME_ENV), dirs::home_dir())
}

/// Путь к `config.toml` в каталоге Codex.
pub fn config_path(codex_home: &Path) -> PathBuf {
    codex_home.join("config.toml")
}

/// Прежняя запись с тем же именем.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviousEntry {
    /// Имена ключей прежней записи. Значения не возвращаются и не показываются: в чужой
    /// записи в `env` мог лежать секрет.
    pub keys: Vec<String>,
    pub existing: Existing,
}

/// Записывает `command` и `args` сервера в документ. Остальные записи не меняются. Если
/// запись `<имя>` уже есть, она остаётся на своём месте (с комментариями над заголовком): у
/// записи нашего бинарника, в том числе с другим профилем, прочие поля (`env`, таймауты,
/// `enabled`) сохраняются, чужая заменяется целиком.
pub fn apply_entry(
    doc: &mut DocumentMut,
    spec: &ServerSpec,
) -> anyhow::Result<Option<PreviousEntry>> {
    let servers = doc
        .entry("mcp_servers")
        .or_insert_with(|| {
            let mut table = Table::new();
            // Без отдельного пустого заголовка `[mcp_servers]`.
            table.set_implicit(true);
            Item::Table(table)
        })
        .as_table_mut()
        .context("`mcp_servers` in the Codex config is not a table; edit it manually")?;

    let Some(item) = servers.get_mut(&spec.name) else {
        servers.insert(&spec.name, new_entry(spec));
        return Ok(None);
    };
    let previous = match item.as_table_like_mut() {
        Some(entry) => {
            let args = entry.get("args").and_then(Item::as_array);
            let existing = Existing::classify(
                entry.get("command").and_then(Item::as_str),
                args.into_iter().flatten().filter_map(Value::as_str),
                &spec.profile,
            );
            let keys = entry.iter().map(|(key, _)| key.to_owned()).collect();
            if existing == Existing::Foreign {
                entry.clear();
            }
            set_command(entry, spec);
            PreviousEntry { keys, existing }
        }
        None => {
            let keys = vec![format!("<{}>", item.type_name())];
            *item = new_entry(spec);
            PreviousEntry {
                keys,
                existing: Existing::Foreign,
            }
        }
    };
    Ok(Some(previous))
}

fn new_entry(spec: &ServerSpec) -> Item {
    let mut table = Table::new();
    set_command(&mut table, spec);
    Item::Table(table)
}

/// Меняет в записи только `command` и `args`. Одинаковые значения не переписываются: у них
/// остаётся своё форматирование.
fn set_command(entry: &mut dyn TableLike, spec: &ServerSpec) {
    if entry.get("command").and_then(Item::as_str) != Some(spec.command.as_str()) {
        set_value(entry, "command", spec.command.as_str().into());
    }
    let same_args = entry
        .get("args")
        .and_then(Item::as_array)
        .is_some_and(|args| {
            args.iter()
                .map(Value::as_str)
                .eq(spec.args.iter().map(|arg| Some(arg.as_str())))
        });
    if !same_args {
        set_value(entry, "args", Array::from_iter(&spec.args).into());
    }
}

/// Меняет значение поля, сохраняя комментарий в его строке.
fn set_value(entry: &mut dyn TableLike, key: &str, mut new: Value) {
    match entry.get_mut(key).and_then(Item::as_value_mut) {
        Some(old) => {
            *new.decor_mut() = old.decor().clone();
            *old = new;
        }
        None => {
            entry.insert(key, Item::Value(new));
        }
    }
}

/// Запись сервера в виде TOML для показа пользователю.
pub fn render_entry(spec: &ServerSpec) -> anyhow::Result<String> {
    let mut doc = DocumentMut::new();
    apply_entry(&mut doc, spec)?;
    Ok(doc.to_string())
}

/// Регистрирует сервер в Codex. Возвращает `false`, если пользователь отказался.
///
/// Чужая запись с тем же именем или запись другого профиля меняется только после явного
/// ответа в терминале: `yes` её не трогает.
pub fn register(
    ui: &mut dyn Ui,
    codex_home: &Path,
    spec: &ServerSpec,
    yes: bool,
) -> anyhow::Result<bool> {
    let name = spec.name.as_str();
    let path = config_path(codex_home);
    let original = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err).with_context(|| format!("failed to read {}", path.display())),
    };
    let mut doc: DocumentMut = original
        .parse()
        .with_context(|| format!("failed to parse {}", path.display()))?;
    let previous = apply_entry(&mut doc, spec)?;

    let mut message = format!(
        "Codex config {} will get:\n\n{}",
        path.display(),
        render_entry(spec)?.trim_end()
    );
    if let Some(previous) = &previous {
        let (existing, keys) = (previous.existing.describe(), previous.keys.join(", "));
        message.push_str(&if previous.existing == Existing::Foreign {
            format!("\n\nIt replaces the existing `{name}` entry ({existing}; keys: {keys}).")
        } else {
            format!(
                "\n\nIt updates `command` and `args` of the existing `{name}` entry \
                 ({existing}; keys: {keys}) and keeps the rest."
            )
        });
    }
    ui.say(&message);
    let other = previous
        .map(|previous| previous.existing)
        .filter(|existing| *existing != Existing::SameProfile);
    if let Some(other) = other {
        ui.say("To keep that entry, re-run connect with another --name.");
        if yes {
            bail!(
                "Codex config already has MCP server `{name}` ({}); it was not changed. Choose \
                 another name with --name, or re-run without --yes to change it",
                other.describe()
            );
        }
        let question = match other {
            Existing::Foreign => format!("Replace the other server `{name}`?"),
            _ => format!("Change `{name}` to profile `{}`?", spec.profile),
        };
        if !ui.confirm(&question, false)? {
            return Ok(false);
        }
    } else if !yes && !ui.confirm("Write the Codex config?", false)? {
        return Ok(false);
    }

    let updated = doc.to_string();
    if updated == original {
        ui.say("Codex config already up to date.");
        return Ok(true);
    }
    if !codex_home.exists() {
        fs::create_dir_all(codex_home)
            .with_context(|| format!("failed to create {}", codex_home.display()))?;
    }
    // Запись по исходному пути (а не через rename), чтобы не сломать symlink на dotfiles.
    fs::write(&path, updated).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(true)
}

/// Исправляет свою запись: меняет только `command` и `args`, остальное в ней (`env`,
/// `enabled`, таймауты) и в файле остаётся. Нет записи или она не наша — ошибка.
pub fn repair(codex_home: &Path, spec: &ServerSpec) -> anyhow::Result<()> {
    let path = config_path(codex_home);
    let text =
        fs::read_to_string(&path).with_context(|| format!("failed to read {}", path.display()))?;
    let mut doc: DocumentMut = text
        .parse()
        .with_context(|| format!("failed to parse {}", path.display()))?;
    let entry = doc
        .get_mut("mcp_servers")
        .and_then(Item::as_table_like_mut)
        .and_then(|servers| servers.get_mut(&spec.name))
        .and_then(Item::as_table_like_mut)
        .filter(|entry| {
            entry
                .get("command")
                .and_then(Item::as_str)
                .is_some_and(is_own_command)
        })
        .with_context(|| {
            format!(
                "{} has no appstore-connect-mcp entry `{}`",
                path.display(),
                spec.name
            )
        })?;
    set_command(entry, spec);
    // Запись по исходному пути, как в `register`.
    fs::write(&path, doc.to_string()).with_context(|| format!("failed to write {}", path.display()))
}

/// Проверка, которую делаем до первого вопроса: Codex поддерживает только пользовательскую
/// область.
pub fn ensure_scope(scope: super::Scope) -> anyhow::Result<()> {
    if scope != super::Scope::User {
        bail!("Codex supports only `--scope user` (config in $CODEX_HOME/config.toml)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::testing::ScriptedUi;

    fn spec() -> ServerSpec {
        ServerSpec {
            name: "appstore-connect".into(),
            profile: "default".into(),
            command: "/usr/local/bin/appstore-connect-mcp".into(),
            args: vec!["serve".into(), "--profile".into(), "default".into()],
        }
    }

    fn answers(values: &[&str]) -> ScriptedUi {
        ScriptedUi {
            answers: values.iter().map(|value| (*value).to_owned()).collect(),
            ..Default::default()
        }
    }

    /// Конфиг с другим сервером, прежней своей записью и записью другого профиля.
    const EXISTING: &str = r#"# Codex config
model = "gpt-5"  # inline comment

[mcp_servers.other_asc]
command = "npx"
args = ["-y", "some-appstore-connect-server"]
env = { ASC_PRIVATE_KEY = "secret-value" }

# our server
[mcp_servers.appstore-connect]
command = "/opt/homebrew/bin/appstore-connect-mcp"
args = ["serve", "--profile", "default"]
env = { SOME = "old-value" }

[mcp_servers.asc-work]
command = "/opt/homebrew/bin/appstore-connect-mcp"
args = ["serve", "--profile", "work"]

[profiles.fast]
model = "gpt-5-mini"
"#;

    #[test]
    fn codex_home_resolution() {
        assert_eq!(
            codex_home(Some("/tmp/codex".into()), Some("/home/u".into())).unwrap(),
            PathBuf::from("/tmp/codex")
        );
        assert_eq!(
            codex_home(Some("".into()), Some("/home/u".into())).unwrap(),
            PathBuf::from("/home/u").join(".codex")
        );
        assert!(codex_home(None, None).is_err());
    }

    #[test]
    fn windows_path_round_trips_through_toml() {
        let exe =
            r"C:\Users\u\AppData\Local\Programs\appstore-connect-mcp\appstore-connect-mcp.exe";
        let spec = ServerSpec {
            command: exe.into(),
            ..spec()
        };
        let mut doc = DocumentMut::new();
        apply_entry(&mut doc, &spec).unwrap();
        let parsed: DocumentMut = doc.to_string().parse().unwrap();
        assert_eq!(
            parsed["mcp_servers"]["appstore-connect"]["command"].as_str(),
            Some(exe)
        );
    }

    #[test]
    fn adds_entry_to_empty_config() {
        let mut doc = DocumentMut::new();
        assert_eq!(apply_entry(&mut doc, &spec()).unwrap(), None);
        assert_eq!(
            doc.to_string(),
            "[mcp_servers.appstore-connect]\ncommand = \"/usr/local/bin/appstore-connect-mcp\"\nargs = [\"serve\", \"--profile\", \"default\"]\n"
        );
    }

    #[test]
    fn own_entry_gets_the_command_and_keeps_everything_else() {
        let mut doc: DocumentMut = EXISTING.parse().unwrap();
        let previous = apply_entry(&mut doc, &spec()).unwrap().unwrap();
        assert_eq!(previous.keys, ["command", "args", "env"]);
        assert_eq!(previous.existing, Existing::SameProfile);
        let expected = EXISTING.replace(
            "command = \"/opt/homebrew/bin/appstore-connect-mcp\"\nargs = [\"serve\", \"--profile\", \"default\"]\n",
            "command = \"/usr/local/bin/appstore-connect-mcp\"\nargs = [\"serve\", \"--profile\", \"default\"]\n",
        );
        assert_ne!(expected, EXISTING);
        assert_eq!(doc.to_string(), expected);
    }

    #[test]
    fn only_foreign_entries_are_replaced_completely() {
        // Свои записи: с другим профилем и флагами, с переменными в отдельной таблице и в
        // одну строку.
        for own in [
            "[mcp_servers.appstore-connect]\n\
             command = \"/old/appstore-connect-mcp\" # ours\n\
             args = [\"serve\", \"--profile\", \"work\", \"--allow-write\"]\n\
             startup_timeout_sec = 30\nenabled = false\n\n\
             [mcp_servers.appstore-connect.env]\nSOME = \"kept\"\n",
            "[mcp_servers]\nappstore-connect = { command = \"appstore-connect-mcp\", args = \
             [\"serve\"], startup_timeout_sec = 30, enabled = false, env = { SOME = \"kept\" } }\n",
        ] {
            let mut doc: DocumentMut = own.parse().unwrap();
            let previous = apply_entry(&mut doc, &spec()).unwrap().unwrap();
            assert_ne!(previous.existing, Existing::Foreign, "{own}");
            let text = doc.to_string();
            assert_eq!(text.contains("# ours"), own.contains("# ours"), "{text}");
            assert!(!text.contains("--allow-write"), "{text}");
            let doc: DocumentMut = text.parse().unwrap();
            let entry = &doc["mcp_servers"]["appstore-connect"];
            assert_eq!(entry["command"].as_str(), Some(spec().command.as_str()));
            assert_eq!(entry["args"].as_array().unwrap().len(), 3);
            assert_eq!(entry["startup_timeout_sec"].as_integer(), Some(30));
            assert_eq!(entry["enabled"].as_bool(), Some(false));
            assert_eq!(entry["env"]["SOME"].as_str(), Some("kept"));
        }

        for foreign in [
            "[mcp_servers.appstore-connect]\ncommand = \"npx\"\nenv = { SOME = \"theirs\" }\n",
            "[mcp_servers]\nappstore-connect = { command = \"npx\", env = { SOME = \"theirs\" } }\n",
        ] {
            let mut doc: DocumentMut = foreign.parse().unwrap();
            let previous = apply_entry(&mut doc, &spec()).unwrap().unwrap();
            assert_eq!(previous.existing, Existing::Foreign, "{foreign}");
            let text = doc.to_string();
            assert!(text.contains(&spec().command), "{text}");
            assert!(!text.contains("theirs"), "{text}");
        }
    }

    #[test]
    fn register_writes_file_in_temp_codex_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("codex-home");
        let mut ui = answers(&["y"]);
        assert!(register(&mut ui, &home, &spec(), false).unwrap());
        let text = fs::read_to_string(config_path(&home)).unwrap();
        assert!(text.contains("[mcp_servers.appstore-connect]"));
        assert!(
            ui.text()
                .contains("args = [\"serve\", \"--profile\", \"default\"]")
        );

        // Повторный запуск ничего не меняет.
        assert!(register(&mut ui, &home, &spec(), true).unwrap());
        assert_eq!(fs::read_to_string(config_path(&home)).unwrap(), text);
        assert!(ui.text().contains("already up to date"));
    }

    #[test]
    fn register_keeps_file_when_declined() {
        for ui in [answers(&["n"]), answers(&[""])] {
            let mut ui = ui;
            let dir = tempfile::tempdir().unwrap();
            fs::write(config_path(dir.path()), EXISTING).unwrap();
            assert!(!register(&mut ui, dir.path(), &spec(), false).unwrap());
            assert_eq!(
                fs::read_to_string(config_path(dir.path())).unwrap(),
                EXISTING
            );
            let text = ui.text();
            assert!(
                text.contains(
                    "updates `command` and `args` of the existing `appstore-connect` entry \
                     (appstore-connect-mcp, the same profile; keys: command, args, env) and \
                     keeps the rest"
                ),
                "{text}"
            );
            // Значения прежней записи (в том числе `env`) не показываются.
            assert!(!text.contains("old-value"), "{text}");
        }
    }

    #[test]
    fn foreign_and_other_profile_entries_need_explicit_answer() {
        for (name, describe, question) in [
            (
                "other_asc",
                "It replaces the existing `other_asc` entry (another server, not \
                 appstore-connect-mcp; keys: command, args, env).",
                "Replace the other server `other_asc`?",
            ),
            (
                "asc-work",
                "of the existing `asc-work` entry (appstore-connect-mcp with another profile, \
                 `work`; keys: command, args) and keeps the rest.",
                "Change `asc-work` to profile `default`?",
            ),
        ] {
            let target = ServerSpec {
                name: name.into(),
                ..spec()
            };
            let dir = tempfile::tempdir().unwrap();
            fs::write(config_path(dir.path()), EXISTING).unwrap();

            // `--yes` такую запись не перезаписывает.
            let mut ui = ScriptedUi::default();
            let err = register(&mut ui, dir.path(), &target, true).unwrap_err();
            assert!(err.to_string().contains("--name"), "{err}");
            assert_eq!(
                fs::read_to_string(config_path(dir.path())).unwrap(),
                EXISTING
            );
            assert!(ui.text().contains(describe), "{}", ui.text());
            assert!(!ui.text().contains("secret-value"), "{}", ui.text());

            let mut ui = answers(&["n"]);
            assert!(!register(&mut ui, dir.path(), &target, false).unwrap());
            assert_eq!(ui.questions, [question]);
            assert_eq!(
                fs::read_to_string(config_path(dir.path())).unwrap(),
                EXISTING
            );

            let mut ui = answers(&["y"]);
            assert!(register(&mut ui, dir.path(), &target, false).unwrap());
            let text = fs::read_to_string(config_path(dir.path())).unwrap();
            assert!(text.contains(&format!("[mcp_servers.{name}]")), "{text}");
            assert!(text.contains("[profiles.fast]"), "{text}");
        }
    }

    #[test]
    fn repair_changes_only_the_command_and_its_arguments() {
        let dir = tempfile::tempdir().unwrap();
        assert!(repair(dir.path(), &spec()).is_err());
        let config = EXISTING.replace(
            "args = [\"serve\", \"--profile\", \"default\"]",
            "args = [\"serve\", \"--allow-write\"]",
        );
        fs::write(config_path(dir.path()), &config).unwrap();
        repair(dir.path(), &spec()).unwrap();
        let expected = config.replace(
            "command = \"/opt/homebrew/bin/appstore-connect-mcp\"\nargs = [\"serve\", \"--allow-write\"]\n",
            "command = \"/usr/local/bin/appstore-connect-mcp\"\nargs = [\"serve\", \"--profile\", \"default\"]\n",
        );
        assert_ne!(expected, config);
        let written = fs::read_to_string(config_path(dir.path())).unwrap();
        assert_eq!(written, expected);

        // Чужая запись и запись, которой нет, не меняются.
        for name in ["other_asc", "missing"] {
            let target = ServerSpec {
                name: name.into(),
                ..spec()
            };
            let err = repair(dir.path(), &target).unwrap_err().to_string();
            assert!(err.contains(name), "{err}");
        }
        let after = fs::read_to_string(config_path(dir.path())).unwrap();
        assert_eq!(after, written);

        // Запись одной строкой.
        fs::write(
            config_path(dir.path()),
            "mcp_servers = { appstore-connect = { command = \"appstore-connect-mcp\", args = [], enabled = false } }\n",
        )
        .unwrap();
        repair(dir.path(), &spec()).unwrap();
        let doc: DocumentMut = fs::read_to_string(config_path(dir.path()))
            .unwrap()
            .parse()
            .unwrap();
        let entry = &doc["mcp_servers"]["appstore-connect"];
        assert_eq!(entry["args"].as_array().unwrap().len(), 3);
        assert_eq!(entry["enabled"].as_bool(), Some(false));
    }

    #[test]
    fn rejects_non_table_mcp_servers() {
        let mut doc: DocumentMut = "mcp_servers = 1\n".parse().unwrap();
        assert!(apply_entry(&mut doc, &spec()).is_err());
    }
}
