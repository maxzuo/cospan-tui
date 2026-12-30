use std::cell::RefCell;
use std::collections::VecDeque;

use serde_json::json;

use super::process::{CommandError, Tool};
use super::*;

const REPOSITORY: &str = "https://github.com/keli-wen/cospan.git";
const LIST_ARGS: &[&str] = &["plugin", "list", "--marketplace", "cospan", "--json"];
const UPGRADE_ARGS: &[&str] = &["plugin", "marketplace", "upgrade", "cospan", "--json"];
const ADD_ARGS: &[&str] = &["plugin", "add", "cospan@cospan", "--json"];

struct Step {
    tool: Tool,
    args: Vec<String>,
    update: bool,
    result: Result<Vec<u8>, CommandError>,
    package_update: Option<PathBuf>,
}

impl Step {
    fn json(tool: Tool, args: &[&str], update: bool, value: serde_json::Value) -> Self {
        Self {
            tool,
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            update,
            result: Ok(serde_json::to_vec(&value).unwrap()),
            package_update: None,
        }
    }

    fn npm_root(path: &Path) -> Self {
        Self {
            result: Ok(format!("{}\n", path.display()).into_bytes()),
            ..Self::json(Tool::Npm, &["root", "--global"], false, json!(null))
        }
    }

    fn plugin_list(path: &Path, version: &str, enabled: bool) -> Self {
        Self::json(
            Tool::Codex,
            LIST_ARGS,
            false,
            json!({
                "installed": [{
                    "pluginId": "cospan@cospan",
                    "version": version,
                    "installed": true,
                    "enabled": enabled,
                    "source": {"source": "local", "path": path},
                    "marketplaceSource": {"sourceType": "git", "source": REPOSITORY},
                }],
                "available": [],
            }),
        )
    }

    fn remote_plugin(version: &str) -> Self {
        Self::json(
            Tool::Curl,
            &[
                "--disable",
                "--silent",
                "--show-error",
                "--fail",
                "--max-time",
                "20",
                "https://raw.githubusercontent.com/keli-wen/cospan/HEAD/.codex-plugin/plugin.json",
            ],
            false,
            json!({"name": "cospan", "version": version}),
        )
    }
}

struct Script(RefCell<VecDeque<Step>>);

impl Runner for &Script {
    fn output(&self, tool: Tool, args: &[&str], update: bool) -> Result<Vec<u8>, CommandError> {
        let step = self
            .0
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected command {tool:?} {args:?}"));
        assert_eq!(
            (tool, args, update),
            (
                step.tool,
                step.args
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice(),
                step.update
            )
        );
        if let Some(path) = step.package_update {
            write_package(&path, "0.4.0");
        }
        step.result
    }
}

impl Script {
    fn start(steps: impl IntoIterator<Item = Step>) -> Self {
        Self(RefCell::new(steps.into_iter().collect()))
    }

    fn complete(&self) {
        assert!(self.0.borrow().is_empty(), "expected additional commands");
    }
}

fn write_package(root: &Path, version: &str) {
    let package = root.join("cospan");
    fs::create_dir_all(&package).unwrap();
    fs::write(
        package.join("package.json"),
        json!({"name": "cospan", "version": version, "repository": {"url": REPOSITORY}})
            .to_string(),
    )
    .unwrap();
}

fn write_marketplace(root: &Path, ref_value: Option<&str>) {
    let mut config =
        format!("[marketplaces.cospan]\nsource_type = \"git\"\nsource = \"{REPOSITORY}\"\n");
    if let Some(ref_value) = ref_value {
        config.push_str(&format!("ref = \"{ref_value}\"\n"));
    }
    fs::write(root.join("config.toml"), config).unwrap();
}

#[test]
fn channels_continue_independently_and_npm_installs_the_checked_version() {
    let root = tempfile::tempdir().unwrap();
    write_package(root.path(), "0.3.0");
    let registry = "--registry=https://registry.npmjs.org/";
    let steps = Script::start([
        Step::npm_root(root.path()),
        Step::json(
            Tool::Npm,
            &[
                "view",
                "--global",
                "--json",
                registry,
                "--prefer-online",
                "--fetch-retries=0",
                "--fetch-timeout=20000",
                "cospan@latest",
                "version",
                "repository.url",
            ],
            false,
            json!({"version": "0.4.0", "repository.url": REPOSITORY}),
        ),
        Step {
            result: Err(CommandError::Failed("unsupported command".into())),
            ..Step::plugin_list(root.path(), "0.3.0", true)
        },
        Step::npm_root(root.path()),
        Step {
            package_update: Some(root.path().into()),
            ..Step::json(
                Tool::Npm,
                &[
                    "install",
                    "--global",
                    registry,
                    "--no-audit",
                    "--no-fund",
                    "--no-progress",
                    "--no-update-notifier",
                    "--fetch-retries=0",
                    "--fetch-timeout=20000",
                    "cospan@0.4.0",
                ],
                true,
                json!(null),
            )
        },
        Step::npm_root(root.path()),
    ]);
    let control = Control::new();
    control.state.lock().unwrap().busy = false;
    let (report, _) = mpsc::channel();
    let outcomes = check_and_apply(&Channels::new(&steps, None), &control, &report);
    assert_eq!(outcomes[0], Status::Updated("0.4.0".into()));
    assert!(matches!(&outcomes[1], Status::Failed(error) if error.contains("listing failed")));
    steps.complete();
}

#[test]
fn disabled_codex_and_missing_npm_installations_stay_untouched() {
    let root = tempfile::tempdir().unwrap();
    let steps = Script::start([
        Step::npm_root(root.path()),
        Step::plugin_list(root.path(), "0.3.0", false),
    ]);
    let channels = Channels::new(&steps, None);
    assert!(matches!(
        channels.check(Channel::Npm).unwrap(),
        Check::Complete(Status::Skipped("global package is not installed"))
    ));
    assert!(matches!(
        channels.check(Channel::Codex).unwrap(),
        Check::Complete(Status::Skipped("disabled"))
    ));
    steps.complete();
}

#[test]
fn pinned_marketplace_is_skipped_when_codex_omits_ref() {
    let root = tempfile::tempdir().unwrap();
    write_marketplace(root.path(), Some("master"));
    let steps = Script::start([Step::plugin_list(root.path(), "0.3.0", true)]);
    let channels = Channels::new(&steps, Some(root.path().into()));
    assert!(matches!(
        channels.check(Channel::Codex).unwrap(),
        Check::Complete(Status::Skipped("marketplace differs from upstream"))
    ));
    steps.complete();
}

#[test]
fn codex_does_not_downgrade_or_install_prereleases() {
    let root = tempfile::tempdir().unwrap();
    write_marketplace(root.path(), None);
    let steps = Script::start([
        Step::plugin_list(root.path(), "0.4.0-rc.2", true),
        Step::remote_plugin("0.3.0"),
        Step::plugin_list(root.path(), "0.4.0-rc.2", true),
        Step::remote_plugin("0.5.0-rc.1"),
    ]);
    let channels = Channels::new(&steps, Some(root.path().into()));
    assert!(matches!(
        channels.check(Channel::Codex).unwrap(),
        Check::Complete(Status::Current(version)) if version == "0.4.0-rc.2"
    ));
    assert!(matches!(
        channels.check(Channel::Codex).unwrap(),
        Check::Complete(Status::Skipped("upstream version is a prerelease"))
    ));
    steps.complete();
}

#[test]
fn codex_adds_only_if_marketplace_refresh_did_not_install_the_update() {
    let root = tempfile::tempdir().unwrap();
    write_marketplace(root.path(), None);
    let market = root.path().join(".codex-plugin");
    fs::create_dir(&market).unwrap();
    fs::write(
        market.join("plugin.json"),
        json!({"name": "cospan", "version": "0.4.0"}).to_string(),
    )
    .unwrap();
    for refreshed_version in ["0.3.0", "0.4.0"] {
        let mut commands = vec![
            Step::plugin_list(root.path(), "0.3.0", true),
            Step::remote_plugin("0.4.0"),
            Step::plugin_list(root.path(), "0.3.0", true),
            Step::json(Tool::Codex, UPGRADE_ARGS, true, json!({"errors": []})),
            Step::plugin_list(root.path(), refreshed_version, true),
        ];
        if refreshed_version == "0.3.0" {
            commands.push(Step::json(
                Tool::Codex,
                ADD_ARGS,
                true,
                json!({"pluginId": "cospan@cospan", "version": "0.4.0"}),
            ));
        }
        let steps = Script::start(commands);
        let channels = Channels::new(&steps, Some(root.path().into()));
        let Check::Update(candidate) = channels.check(Channel::Codex).unwrap() else {
            panic!("expected plugin update");
        };
        assert_eq!(
            channels.apply(candidate).unwrap(),
            Status::Updated("0.4.0".into())
        );
        steps.complete();
    }
}

#[test]
fn cache_serializes_workers_and_preserves_independent_results() {
    let dir = tempfile::tempdir().unwrap();
    let mut lock = lock_cache(dir.path()).unwrap().unwrap();
    assert!(lock_cache(dir.path()).unwrap().is_none());
    assert!(recent_results(&mut lock, 5).unwrap().is_none());
    save_results(
        &mut lock,
        5,
        [
            Status::Current("0.3.0".into()),
            Status::Failed("offline".into()),
        ],
    )
    .unwrap();
    drop(lock);
    let mut lock = lock_cache(dir.path()).unwrap().unwrap();
    let (delay, results) = recent_results(&mut lock, 5).unwrap().unwrap();
    assert!(delay <= CHECK_INTERVAL && !delay.is_zero());
    assert_eq!(results, ["0.3.0 up to date", "offline"]);
    lock.rewind().unwrap();
    assert!(recent_results(&mut lock, 6).unwrap().is_none());
}
