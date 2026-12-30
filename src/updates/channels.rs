use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::process::{CommandError, MAX_OUTPUT, Runner, Tool};
use super::{Channel, Status};

const REGISTRY: &str = "--registry=https://registry.npmjs.org/";
const MANIFEST_URL: &str =
    "https://raw.githubusercontent.com/keli-wen/cospan/HEAD/.codex-plugin/plugin.json";
const PLUGIN_ID: &str = "cospan@cospan";
const PLUGIN_LIST: &[&str] = &["plugin", "list", "--marketplace", "cospan", "--json"];

pub enum Check {
    Update(Candidate),
    Complete(Status),
}

pub struct Candidate {
    channel: Channel,
    version: Version,
}

impl Candidate {
    pub fn version(&self) -> &str {
        &self.version.text
    }
}

pub struct Channels<R> {
    runner: R,
    codex_home: Option<PathBuf>,
}

impl<R: Runner> Channels<R> {
    pub fn new(runner: R, codex_home: Option<PathBuf>) -> Self {
        Self { runner, codex_home }
    }

    pub fn check(&self, channel: Channel) -> Result<Check, String> {
        let (installed, upstream) = match channel {
            Channel::Npm => {
                let installed = match self.npm_installed()? {
                    Installed::Present(version) => version,
                    Installed::Skipped(reason) => {
                        return Ok(Check::Complete(Status::Skipped(reason)));
                    }
                };
                let args = [
                    "view",
                    "--global",
                    "--json",
                    REGISTRY,
                    "--prefer-online",
                    "--fetch-retries=0",
                    "--fetch-timeout=20000",
                    "cospan@latest",
                    "version",
                    "repository.url",
                ];
                let metadata = self.json(Tool::Npm, &args, false, "registry check")?;
                if !official_repo(metadata["repository.url"].as_str()) {
                    return Err("unrecognized npm package source".into());
                }
                (installed, version(&metadata)?)
            }
            Channel::Codex => {
                let installed = match self.plugin_installed()? {
                    Installed::Present(plugin) => plugin.version,
                    Installed::Skipped(reason) => {
                        return Ok(Check::Complete(Status::Skipped(reason)));
                    }
                };
                let args = [
                    "--disable",
                    "--silent",
                    "--show-error",
                    "--fail",
                    "--max-time",
                    "20",
                    MANIFEST_URL,
                ];
                let manifest = self.json(Tool::Curl, &args, false, "marketplace check")?;
                (installed, plugin_version(&manifest)?)
            }
        };
        let status = if !upstream.stable {
            Status::Skipped("upstream version is a prerelease")
        } else if upstream.newer_than(&installed) {
            return Ok(Check::Update(Candidate {
                channel,
                version: upstream,
            }));
        } else {
            Status::Current(installed.text)
        };
        Ok(Check::Complete(status))
    }

    pub fn apply(&self, candidate: Candidate) -> Result<Status, String> {
        match candidate.channel {
            Channel::Npm => self.update_npm(candidate.version),
            Channel::Codex => self.update_plugin(candidate.version),
        }
    }

    fn npm_installed(&self) -> Result<Installed<Version>, String> {
        let bytes = match self.runner.output(Tool::Npm, &["root", "--global"], false) {
            Ok(bytes) => bytes,
            Err(CommandError::Missing) => return Ok(Installed::Skipped("npm unavailable")),
            Err(error) => return Err(command_error(Tool::Npm, "global root", error)),
        };
        let root = std::str::from_utf8(&bytes)
            .map(|root| Path::new(root.trim()))
            .ok()
            .filter(|path| path.is_absolute())
            .ok_or("invalid npm global root")?;
        let package = root.join("cospan");
        // An npm link represents a checkout the user manages separately.
        match fs::symlink_metadata(&package) {
            Ok(metadata) if !metadata.is_dir() => {
                return Ok(Installed::Skipped("global package is linked"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Installed::Skipped("global package is not installed"));
            }
            Err(_) => return Err("cannot inspect global package".into()),
        }
        let manifest = read_json(&package.join("package.json"), "npm package manifest")?;
        if manifest["name"] != "cospan" || !official_repo(manifest["repository"]["url"].as_str()) {
            return Ok(Installed::Skipped("unrecognized global package"));
        }
        version(&manifest).map(Installed::Present)
    }

    fn update_npm(&self, latest: Version) -> Result<Status, String> {
        let installed = match self.npm_installed()? {
            Installed::Present(version) => version,
            Installed::Skipped(reason) => return Ok(Status::Skipped(reason)),
        };
        if !latest.newer_than(&installed) {
            return Ok(Status::Current(installed.text));
        }
        let package = format!("cospan@{}", latest.text);
        let args = [
            "install",
            "--global",
            REGISTRY,
            "--no-audit",
            "--no-fund",
            "--no-progress",
            "--no-update-notifier",
            "--fetch-retries=0",
            "--fetch-timeout=20000",
            &package,
        ];
        self.runner
            .output(Tool::Npm, &args, true)
            .map_err(|error| command_error(Tool::Npm, "install", error))?;
        match self.npm_installed()? {
            Installed::Present(version) if version.reaches(&latest) => {
                Ok(Status::Updated(version.text))
            }
            _ => Err(format!("could not verify npm {}", latest.text)),
        }
    }

    fn plugin_installed(&self) -> Result<Installed<Plugin>, String> {
        let bytes = match self.runner.output(Tool::Codex, PLUGIN_LIST, false) {
            Ok(bytes) => bytes,
            Err(CommandError::Missing) => return Ok(Installed::Skipped("codex unavailable")),
            Err(error) => return Err(command_error(Tool::Codex, "listing", error)),
        };
        let result = parse_json(&bytes, "codex plugin list")?;
        let installed = result["installed"]
            .as_array()
            .ok_or("invalid codex plugin list")?;
        let Some(plugin) = installed.iter().find(|item| item["pluginId"] == PLUGIN_ID) else {
            return Ok(Installed::Skipped("not installed"));
        };
        if plugin["installed"] != true || plugin["enabled"] != true {
            return Ok(Installed::Skipped("disabled"));
        }
        let marketplace = &plugin["marketplaceSource"];
        if marketplace["sourceType"] != "git"
            || !official_repo(marketplace["source"].as_str())
            || !marketplace["ref"].is_null()
            || !self.unpinned_marketplace()?
        {
            return Ok(Installed::Skipped("marketplace differs from upstream"));
        }
        let root = plugin["source"]["path"]
            .as_str()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or("invalid codex marketplace plugin path")?;
        let version = version(plugin)?;
        Ok(Installed::Present(Plugin { version, root }))
    }

    fn unpinned_marketplace(&self) -> Result<bool, String> {
        // Codex's list output omits the ref of some Git marketplaces.
        let Some(home) = &self.codex_home else {
            return Ok(false);
        };
        let bytes = read_metadata(&home.join("config.toml"), "Codex config")?;
        let config = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| text.parse::<toml::Table>().ok())
            .ok_or("invalid Codex config")?;
        let marketplace = config
            .get("marketplaces")
            .and_then(|marketplaces| marketplaces.get("cospan"))
            .and_then(toml::Value::as_table);
        Ok(marketplace.is_some_and(|marketplace| {
            marketplace.get("ref").is_none()
                && marketplace.get("source_type").and_then(toml::Value::as_str) == Some("git")
                && official_repo(marketplace.get("source").and_then(toml::Value::as_str))
        }))
    }

    fn update_plugin(&self, latest: Version) -> Result<Status, String> {
        let installed = match self.plugin_installed()? {
            Installed::Present(plugin) => plugin.version,
            Installed::Skipped(reason) => return Ok(Status::Skipped(reason)),
        };
        if !latest.newer_than(&installed) {
            return Ok(Status::Current(installed.text));
        }
        let upgrade = self.json(
            Tool::Codex,
            &["plugin", "marketplace", "upgrade", "cospan", "--json"],
            true,
            "marketplace upgrade",
        )?;
        if !upgrade["errors"].as_array().is_some_and(Vec::is_empty) {
            return Err("Codex could not refresh the marketplace".into());
        }
        let plugin = match self.plugin_installed()? {
            Installed::Present(plugin) => plugin,
            Installed::Skipped(reason) => return Ok(Status::Skipped(reason)),
        };
        if plugin.version.reaches(&latest) {
            return Ok(Status::Updated(plugin.version.text));
        }
        let manifest = read_json(
            &plugin.root.join(".codex-plugin/plugin.json"),
            "marketplace plugin manifest",
        )?;
        let available = plugin_version(&manifest)?;
        if !available.reaches(&latest) || !available.newer_than(&plugin.version) {
            return Err(format!("marketplace has not reached {}", latest.text));
        }
        let added = self.json(
            Tool::Codex,
            &["plugin", "add", PLUGIN_ID, "--json"],
            true,
            "plugin install",
        )?;
        if added["pluginId"] == PLUGIN_ID {
            let installed = version(&added)?;
            if installed.reaches(&latest) {
                return Ok(Status::Updated(installed.text));
            }
        }
        Err(format!("could not verify Codex plugin {}", latest.text))
    }

    fn json(&self, tool: Tool, args: &[&str], update: bool, step: &str) -> Result<Value, String> {
        let bytes = self
            .runner
            .output(tool, args, update)
            .map_err(|error| command_error(tool, step, error))?;
        parse_json(&bytes, step)
    }
}

enum Installed<T> {
    Present(T),
    Skipped(&'static str),
}

struct Plugin {
    version: Version,
    root: PathBuf,
}

fn command_error(tool: Tool, step: &str, error: CommandError) -> String {
    match error {
        CommandError::Missing => format!("{} unavailable for {step}", tool.name()),
        CommandError::Failed(error) => format!("{step} failed ({error})"),
    }
}

fn parse_json(bytes: &[u8], label: &str) -> Result<Value, String> {
    serde_json::from_slice(bytes).map_err(|_| format!("invalid {label} JSON"))
}

fn read_json(path: &Path, label: &str) -> Result<Value, String> {
    parse_json(&read_metadata(path, label)?, label)
}

fn read_metadata(path: &Path, label: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_OUTPUT + 1).read_to_end(&mut bytes))
        .map_err(|_| format!("cannot read {label}"))?;
    if bytes.len() as u64 > MAX_OUTPUT {
        return Err(format!("{label} exceeds 512 KiB"));
    }
    Ok(bytes)
}

fn official_repo(url: Option<&str>) -> bool {
    let url = url.map(|url| url.trim_end_matches('/'));
    matches!(
        url.map(|url| url.strip_prefix("git+").unwrap_or(url)),
        Some("https://github.com/keli-wen/cospan" | "https://github.com/keli-wen/cospan.git")
    )
}

fn plugin_version(manifest: &Value) -> Result<Version, String> {
    if manifest["name"] != "cospan" {
        return Err("unexpected marketplace plugin".into());
    }
    version(manifest)
}

#[derive(Debug, Eq, PartialEq)]
struct Version {
    text: String,
    core: [u64; 3],
    stable: bool,
}

impl Version {
    fn parse(text: &str) -> Option<Self> {
        if text.len() > 80 {
            return None;
        }
        let (release, build) = text
            .split_once('+')
            .map_or((text, None), |(release, build)| (release, Some(build)));
        let (core, pre) = release
            .split_once('-')
            .map_or((release, None), |(core, pre)| (core, Some(pre)));
        if [build, pre].into_iter().flatten().any(|suffix| {
            suffix.split('.').any(|part| {
                part.is_empty()
                    || !part
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
            })
        }) {
            return None;
        }
        let mut parts = core.split('.');
        let mut numbers = [0; 3];
        for number in &mut numbers {
            let part = parts.next()?;
            if !part.bytes().all(|ch| ch.is_ascii_digit())
                || (part.starts_with('0') && part.len() > 1)
            {
                return None;
            }
            *number = part.parse().ok()?;
        }
        parts.next().is_none().then(|| Self {
            text: text.into(),
            core: numbers,
            stable: pre.is_none(),
        })
    }

    fn newer_than(&self, installed: &Self) -> bool {
        self.stable
            && (self.core > installed.core || (self.core == installed.core && !installed.stable))
    }

    fn reaches(&self, latest: &Self) -> bool {
        self.stable && self.core >= latest.core
    }
}

fn version(value: &Value) -> Result<Version, String> {
    value["version"]
        .as_str()
        .and_then(Version::parse)
        .ok_or_else(|| "invalid or missing version".to_owned())
}
