// Marketplaces and skills-directory plugins adapted from groundrules (MIT),
// src/claude/plugins.rs.
//! Plugins that load and the hook files they ship.
//!
//! Three sources: installed plugins turned on in `enabledPlugins`; plugin folders under a
//! `skills/` directory (`<name>@skills-dir`); and plugins listed by relative path in a local
//! marketplace that the repository declares in `extraKnownMarketplaces`.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use super::load::{Kind, Scope, read_object};
use super::merge::{Node, SrcId};
use super::resolve::Resolved;
use crate::model::HookStatus;

/// A marketplace a repository settings file declares in
/// `extraKnownMarketplaces`.
#[derive(Debug, Clone)]
struct Marketplace {
    name: String,
    declared_in: SrcId,
    /// The `source` object.
    source: Value,
    /// Whether Claude Code registers it: after trust in the folder that
    /// holds the settings file, unless managed policy blocks the source.
    status: HookStatus,
    /// The marketplace root, when the source is a local path.
    root: Option<PathBuf>,
}

impl Marketplace {
    /// The source in one line: `github acme/tools`, `directory ./`.
    fn describe(&self) -> String {
        let kind = self
            .source
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let target = ["repo", "url", "path", "package", "name"]
            .iter()
            .find_map(|k| self.source.get(*k).and_then(Value::as_str))
            .unwrap_or("");
        format!("{kind} {target}").trim_end().to_string()
    }
}

/// An enabled plugin that is on disk.
#[derive(Debug, Clone)]
pub struct Plugin {
    /// `name@marketplace`.
    pub id: String,
    /// The scope its hooks count as: that of the settings file or folder that turns it on.
    pub scope: Scope,
    /// The plugin folder, exposed as `CLAUDE_PLUGIN_ROOT`.
    pub root: PathBuf,
    /// The plugin's persistent directory, exposed as `CLAUDE_PLUGIN_DATA`.
    pub data_dir: PathBuf,
    /// `.claude-plugin/plugin.json`, when the plugin has one.
    pub manifest: Option<Value>,
    /// Whether the plugin loads. Its hooks can be turned off on top.
    pub status: HookStatus,
}

/// One file (or inline manifest block) holding a plugin's event map.
#[derive(Debug, Clone)]
pub struct HookFile {
    pub path: PathBuf,
    /// The event map: `{"PreToolUse": [{"matcher": ..., "hooks": [...]}], ...}`.
    pub events: Value,
}

/// Every plugin that loads, or would without managed policy or trust in the way: installed
/// ones, those of local marketplaces the repository declares, and skills-directory ones.
/// Plugins that are enabled but missing get a line in `notes`.
pub fn enabled(r: &Resolved, notes: &mut Vec<String>) -> Vec<Plugin> {
    let mut out = turned_on(r, notes);
    out.extend(skills_dir(r, notes));
    out
}

/// Plugins turned on in the merged `enabledPlugins`: the copy installed for this project,
/// else the one in a marketplace the repository declares.
fn turned_on(r: &Resolved, notes: &mut Vec<String>) -> Vec<Plugin> {
    let Some(Node::Object(entries)) = r.settings.get("enabledPlugins") else {
        return Vec::new();
    };
    let installed_path = r.paths.plugins_dir.join("installed_plugins.json");
    let installed = match read_object(&installed_path) {
        Some(Ok(v)) => Some(v),
        Some(Err(why)) => {
            notes.push(format!(
                "{} is ignored ({why}), so no plugin hooks are read",
                r.paths.display(&installed_path)
            ));
            return Vec::new();
        }
        None => None,
    };

    let marketplaces = repo_marketplaces(r);
    let mut out = Vec::new();
    for (id, node) in entries {
        let Node::Scalar(leaf) = node else { continue };
        if leaf.value != Value::Bool(true) {
            continue;
        }
        // Loaded from their folder, whether or not they are listed here.
        if id.ends_with("@skills-dir") {
            continue;
        }
        let enabled_in = r.paths.display(&r.loaded.sources[leaf.src].path);
        let root = installed
            .as_ref()
            .and_then(|v| install_path(v, id, &r.paths.project));
        let (name, market) = id.split_once('@').unwrap_or((id, ""));
        let declared = marketplaces.iter().find(|m| m.name == market);
        match (root, declared) {
            (None, Some(m)) => out.extend(from_marketplace(r, m, name, id, notes)),
            (None, None) => notes.push(format!(
                "Plugin {id} is enabled in {enabled_in} but not installed, so its hooks don't run"
            )),
            (Some(root), _) if !root.is_dir() => notes.push(format!(
                "Plugin {id} is enabled in {enabled_in} but not on disk at {}, so its hooks don't run",
                r.paths.display(&root)
            )),
            // `hook_status` makes a plugin that only repo settings enable wait for trust.
            (Some(root), _) => {
                out.extend(load(r, id, r.scope(leaf.src), root, HookStatus::Active, notes));
            }
        }
    }
    out
}

/// A plugin of a marketplace the repository declares, when it isn't
/// installed. Claude Code loads it in place only when the marketplace is a
/// local path and lists the plugin by relative path; otherwise it doesn't
/// load until someone installs it.
fn from_marketplace(
    r: &Resolved,
    m: &Marketplace,
    name: &str,
    id: &str,
    notes: &mut Vec<String>,
) -> Option<Plugin> {
    let declared_in = r.paths.display(&r.loaded.sources[m.declared_in].path);
    let skip = |why: String, notes: &mut Vec<String>| {
        notes.push(format!(
            "Plugin {id} is enabled from marketplace {}, which {declared_in} declares, but {why}",
            m.name
        ));
        None
    };
    if let HookStatus::Ignored(why) = &m.status {
        return skip(format!("{why}, so it doesn't load"), notes);
    }
    let Some(root) = &m.root else {
        return skip(
            format!(
                "it isn't installed and the marketplace ({}) is not on disk, so it doesn't load at session start and its files are not read",
                m.describe()
            ),
            notes,
        );
    };
    let index_path = root.join(".claude-plugin/marketplace.json");
    let index = match read_object(&index_path) {
        Some(Ok(v)) => v,
        Some(Err(why)) => {
            return skip(
                format!("{} is invalid ({why})", r.paths.display(&index_path)),
                notes,
            );
        }
        None => {
            return skip(
                format!("{} doesn't exist", r.paths.display(&index_path)),
                notes,
            );
        }
    };
    let entry = index
        .get("plugins")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|p| p.get("name").and_then(Value::as_str) == Some(name));
    let Some(entry) = entry else {
        return skip("the marketplace doesn't list it".into(), notes);
    };
    let dir = match entry.get("source") {
        Some(Value::String(rel)) if rel.starts_with("./") => plugin_path(root, rel),
        Some(Value::String(bare)) => {
            let under = index
                .get("metadata")
                .and_then(|m| m.get("pluginRoot"))
                .and_then(Value::as_str)
                .unwrap_or("./");
            plugin_path(root, under).and_then(|base| plugin_path(&base, &format!("./{bare}")))
        }
        _ => {
            return skip(
                "its source is outside the marketplace, which Claude Code doesn't fetch for project settings, so it doesn't load until someone installs it".into(),
                notes,
            );
        }
    };
    let Some(dir) = dir.filter(|d| d.is_dir()) else {
        return skip(
            "its folder is missing or outside the marketplace".into(),
            notes,
        );
    };
    const INLINE: &[&str] = &["commands", "agents", "skills", "hooks", "mcpServers"];
    if INLINE.iter().any(|k| entry.get(*k).is_some()) {
        notes.push(format!(
            "Plugin {id}: components its marketplace entry declares are not read"
        ));
    }
    load(r, id, Scope::Project, dir, m.status.clone(), notes)
}

/// Marketplaces the project and local settings files declare. When both
/// declare a name, the local file's entry is used.
fn repo_marketplaces(r: &Resolved) -> Vec<Marketplace> {
    let mut out: Vec<Marketplace> = Vec::new();
    for (src, source, doc) in r.loaded.of_kind(Kind::Settings) {
        if !source.scope.is_repo() {
            continue;
        }
        let Some(Value::Object(entries)) = doc.get("extraKnownMarketplaces") else {
            continue;
        };
        // The folder holding `.claude/`.
        let folder = source
            .path
            .parent()
            .and_then(Path::parent)
            .unwrap_or(&r.paths.project);
        for (name, entry) in entries {
            let Some(market @ Value::Object(_)) = entry.get("source") else {
                continue;
            };
            // Policy lists absolute paths, so match a local source by the
            // path it resolves to.
            let mut resolved = market.clone();
            if let Some(path) = market.get("path").and_then(Value::as_str) {
                resolved["path"] = Value::from(folder.join(path).to_string_lossy().into_owned());
            }
            let status = if let Some(why) = marketplace_blocked(r, &resolved) {
                HookStatus::Ignored(why.into())
            } else if r.trusted_folder(folder) {
                HookStatus::Active
            } else {
                HookStatus::AfterTrust
            };
            let local = |key: &str| {
                let path = Path::new(market.get(key)?.as_str()?);
                // Unverified: assumes a relative path resolves against the
                // folder holding `.claude/`.
                // `components` drops the `.` of `./`, which would end up in CLAUDE_PLUGIN_ROOT.
                Some(folder.join(path).components().collect::<PathBuf>())
            };
            let root = match market.get("source").and_then(Value::as_str) {
                Some("directory") => local("path"),
                Some("file") => {
                    local("path").and_then(|f| Some(f.parent()?.parent()?.to_path_buf()))
                }
                _ => None,
            };
            let m = Marketplace {
                name: name.clone(),
                declared_in: src,
                source: market.clone(),
                status,
                root,
            };
            match out.iter_mut().find(|o| o.name == *name) {
                Some(o) if source.scope == Scope::Local => *o = m,
                Some(_) => {}
                None => out.push(m),
            }
        }
    }
    out
}

/// Entries of a managed marketplace list, and whether any managed file sets
/// it.
fn managed_list(r: &Resolved, key: &str) -> Option<Vec<Value>> {
    let mut set = false;
    let mut out = Vec::new();
    for (_, source, doc) in r.loaded.of_kind(Kind::Settings) {
        if source.scope != Scope::Managed {
            continue;
        }
        if let Some(Value::Array(list)) = doc.get(key) {
            set = true;
            out.extend(list.iter().cloned());
        }
    }
    set.then_some(out)
}

/// Whether a policy entry names this source. Pattern entries (`hostPattern`,
/// `pathPattern`) are regular expressions and are not evaluated.
fn same_source(policy: &Value, source: &Value) -> bool {
    let field = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let kind = field(policy, "source");
    if kind != field(source, "source") {
        return false;
    }
    let path_matches = match (field(policy, "path"), field(source, "path")) {
        (None, _) => true,
        (Some(p), Some(s)) => Path::new(&p) == Path::new(&s),
        (Some(_), None) => false,
    };
    path_matches
        && ["repo", "url", "ref"]
            .iter()
            .all(|k| field(policy, k).is_none() || field(policy, k) == field(source, k))
}

fn is_pattern(policy: &Value) -> bool {
    matches!(
        policy.get("source").and_then(Value::as_str),
        Some("hostPattern" | "pathPattern")
    )
}

/// Why managed `blockedMarketplaces` or `strictKnownMarketplaces` blocks
/// this marketplace source, if it does.
fn marketplace_blocked(r: &Resolved, source: &Value) -> Option<&'static str> {
    if let Some(blocked) = managed_list(r, "blockedMarketplaces") {
        if blocked.iter().any(|p| same_source(p, source)) {
            return Some("managed blockedMarketplaces blocks this marketplace");
        }
    }
    let allowed = managed_list(r, "strictKnownMarketplaces")?;
    // Unverified: a pattern entry might allow this source; without evaluating
    // it, the marketplace is treated as allowed.
    if allowed
        .iter()
        .any(|p| same_source(p, source) || is_pattern(p))
    {
        return None;
    }
    Some("managed strictKnownMarketplaces doesn't allow this marketplace")
}

/// Plugin folders under `~/.claude/skills/` and the project's
/// `.claude/skills/`. Only the working directory's folder counts: parent
/// folders are not searched for plugins.
fn skills_dir(r: &Resolved, notes: &mut Vec<String>) -> Vec<Plugin> {
    let user = r.paths.config_dir.join("skills");
    let project = r.paths.project.join(".claude/skills");
    let mut dirs = vec![(Scope::User, user.clone())];
    if project != user {
        dirs.push((Scope::Project, project));
    }
    let skills_dir = serde_json::json!({"source": "skills-dir"});
    let blocked = if managed_list(r, "blockedMarketplaces")
        .is_some_and(|l| l.iter().any(|p| same_source(p, &skills_dir)))
    {
        Some("managed blockedMarketplaces blocks skills-directory plugins")
    } else if managed_list(r, "strictKnownMarketplaces")
        .is_some_and(|l| !l.iter().any(|p| same_source(p, &skills_dir)))
    {
        Some("managed strictKnownMarketplaces doesn't allow skills-directory plugins")
    } else {
        None
    };

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (scope, dir) in dirs {
        let mut folders: Vec<PathBuf> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join(".claude-plugin/plugin.json").is_file())
            .collect();
        folders.sort();
        for root in folders {
            let manifest = read_object(&root.join(".claude-plugin/plugin.json"));
            let name = match &manifest {
                Some(Ok(m)) => m.get("name").and_then(Value::as_str).map(str::to_string),
                _ => None,
            }
            .unwrap_or_else(|| {
                root.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into()
            });
            let id = format!("{name}@skills-dir");
            // Unverified: assumes the user folder wins a name clash, as user
            // skills do, and that enabledPlugins can turn one off.
            if !seen.insert(id.clone()) {
                notes.push(format!(
                    "Plugin {id} in {} is skipped: a plugin with that name is already loaded",
                    r.paths.display(&root)
                ));
                continue;
            }
            let off = r
                .settings
                .leaf(&format!("enabledPlugins.{id}"))
                .is_some_and(|l| l.value == Value::Bool(false));
            let status = match (blocked, off) {
                (Some(why), _) => HookStatus::Ignored(why.into()),
                (None, true) => {
                    HookStatus::Ignored("the plugin is turned off in enabledPlugins".into())
                }
                (None, false) if scope.is_repo() && !r.trusted_folder(&r.paths.project) => {
                    HookStatus::AfterTrust
                }
                _ => HookStatus::Active,
            };
            out.extend(load(r, &id, scope, root, status, notes));
        }
    }
    out
}

/// Read the manifest of a plugin folder. An invalid manifest means the plugin doesn't load.
fn load(
    r: &Resolved,
    id: &str,
    scope: Scope,
    root: PathBuf,
    status: HookStatus,
    notes: &mut Vec<String>,
) -> Option<Plugin> {
    let manifest_path = root.join(".claude-plugin/plugin.json");
    let manifest = match read_object(&manifest_path) {
        Some(Ok(v)) => Some(v),
        Some(Err(why)) => {
            notes.push(format!(
                "Plugin {id} doesn't load: {} is invalid ({why})",
                r.paths.display(&manifest_path)
            ));
            return None;
        }
        None => None,
    };
    Some(Plugin {
        id: id.to_string(),
        scope,
        data_dir: r.paths.plugins_dir.join("data").join(data_id(id)),
        root,
        manifest,
        status,
    })
}

impl Plugin {
    /// The name its skills, commands and subagents are namespaced with.
    pub fn name(&self) -> &str {
        self.id.split('@').next().unwrap_or(&self.id)
    }

    pub fn manifest_path(&self) -> PathBuf {
        self.root.join(".claude-plugin/plugin.json")
    }

    /// Paths the manifest gives under `key`: one `./` path or a list of them.
    /// Paths outside the plugin go to `notes`.
    pub fn manifest_paths(
        &self,
        key: &str,
        display: &dyn Fn(&Path) -> String,
        notes: &mut Vec<String>,
    ) -> Option<Vec<PathBuf>> {
        let entries: Vec<&Value> = match self.manifest.as_ref()?.get(key)? {
            Value::Array(list) => list.iter().collect(),
            one => vec![one],
        };
        let mut out = Vec::new();
        for entry in entries {
            match entry
                .as_str()
                .map(|rel| (rel, plugin_path(&self.root, rel)))
            {
                Some((_, Some(path))) => out.push(path),
                Some((rel, None)) => notes.push(format!(
                    "Plugin {}: {key} path {rel:?} in {} is outside the plugin, so it isn't read",
                    self.id,
                    display(&self.manifest_path())
                )),
                None => notes.push(format!(
                    "Plugin {}: a {key} entry in {} is not a path",
                    self.id,
                    display(&self.manifest_path())
                )),
            }
        }
        Some(out)
    }
}

/// The install record that applies to `project`: one made for this project first, else a
/// user-wide one. Accepts a list of records (version 2) or a single record.
fn install_path(installed: &Value, id: &str, project: &Path) -> Option<PathBuf> {
    let records: Vec<&Value> = match installed.get("plugins")?.get(id)? {
        Value::Array(list) => list.iter().collect(),
        one @ Value::Object(_) => vec![one],
        _ => return None,
    };
    let for_project = |e: &Value| {
        matches!(
            e.get("scope").and_then(Value::as_str),
            Some("project" | "local")
        )
    };
    let applies = |e: &Value| {
        !for_project(e)
            || e.get("projectPath")
                .and_then(Value::as_str)
                .is_some_and(|p| project.starts_with(p))
    };
    let record = records
        .iter()
        .find(|e| for_project(e) && applies(e))
        .or_else(|| records.iter().find(|e| applies(e)))?;
    record
        .get("installPath")
        .and_then(Value::as_str)
        .map(PathBuf::from)
}

/// `<id>` in `plugins/data/<id>`: every character other than a letter, digit, `_` or `-`
/// becomes `-`.
fn data_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// The plugin's hook files: `hooks/hooks.json`, then whatever `.claude-plugin/plugin.json`
/// declares under `hooks` (file paths, inline event maps, or a list of both). Problems go to
/// `notes`, with paths shown by `display`.
pub fn hook_files(
    plugin: &Plugin,
    display: &dyn Fn(&Path) -> String,
    notes: &mut Vec<String>,
) -> Vec<HookFile> {
    let id = &plugin.id;
    let default = plugin.root.join("hooks/hooks.json");
    let manifest_path = plugin.manifest_path();

    let mut out = Vec::new();
    read_hook_file(id, &default, display, notes, &mut out);

    let declared = plugin.manifest.as_ref().and_then(|m| m.get("hooks"));
    let declared: Vec<&Value> = match declared {
        None => Vec::new(),
        Some(Value::Array(list)) => list.iter().collect(),
        Some(one) => vec![one],
    };
    for entry in declared {
        match entry {
            Value::Object(_) => out.push(HookFile {
                path: manifest_path.clone(),
                events: entry.clone(),
            }),
            Value::String(rel) => match plugin_path(&plugin.root, rel) {
                Some(path) if path == default => {}
                Some(path) => read_hook_file(id, &path, display, notes, &mut out),
                None => notes.push(format!(
                    "Plugin {id}: hooks path {rel:?} in {} is outside the plugin, so it isn't read",
                    display(&manifest_path)
                )),
            },
            _ => notes.push(format!(
                "Plugin {id}: a hooks entry in {} is neither a path nor an object",
                display(&manifest_path)
            )),
        }
    }
    out
}

/// Read a hooks file, which wraps its event map in a top-level `hooks` key.
fn read_hook_file(
    id: &str,
    path: &Path,
    display: &dyn Fn(&Path) -> String,
    notes: &mut Vec<String>,
    out: &mut Vec<HookFile>,
) {
    match read_object(path) {
        None => {}
        Some(Err(why)) => notes.push(format!("Plugin {id}: {} is ignored ({why})", display(path))),
        Some(Ok(doc)) => match doc.get("hooks") {
            Some(events @ Value::Object(_)) => out.push(HookFile {
                path: path.to_path_buf(),
                events: events.clone(),
            }),
            _ => notes.push(format!(
                "Plugin {id}: {} has no top-level \"hooks\" object, so it isn't read",
                display(path)
            )),
        },
    }
}

/// A component path from the manifest, which must start with `./` and stay inside the plugin.
fn plugin_path(root: &Path, rel: &str) -> Option<PathBuf> {
    let rel = Path::new(rel.strip_prefix("./")?);
    if rel
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    Some(root.join(rel))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn data_id_replaces_separators() {
        assert_eq!(
            data_id("vercel@claude-plugins-official"),
            "vercel-claude-plugins-official"
        );
        assert_eq!(data_id("a.b@c_d"), "a-b-c_d");
    }

    #[test]
    fn install_path_prefers_this_projects_record() {
        let installed = json!({"plugins": {"p@m": [
            {"scope": "user", "installPath": "/user"},
            {"scope": "project", "projectPath": "/other", "installPath": "/other-copy"},
            {"scope": "project", "projectPath": "/work", "installPath": "/work-copy"},
        ]}});
        let at = |p: &str| install_path(&installed, "p@m", Path::new(p));
        assert_eq!(at("/work/sub"), Some(PathBuf::from("/work-copy")));
        assert_eq!(at("/elsewhere"), Some(PathBuf::from("/user")));
    }

    #[test]
    fn plugin_path_stays_inside() {
        let root = Path::new("/p");
        assert_eq!(
            plugin_path(root, "./x/h.json"),
            Some(PathBuf::from("/p/x/h.json"))
        );
        assert_eq!(plugin_path(root, "x/h.json"), None);
        assert_eq!(plugin_path(root, "./../h.json"), None);
        assert_eq!(plugin_path(root, ".//etc/h.json"), None);
    }
}
