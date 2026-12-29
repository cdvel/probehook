// Adapted from groundrules (MIT), src/claude/frontmatter.rs.
//! Skills, custom commands and subagents, including those of plugins, and the hooks their
//! frontmatter defines. Those hooks run only while the skill, command or subagent does.
//!
//! Not read: skills in nested subdirectories, which load when Claude first reads a file there.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use yaml_rust2::{Yaml, YamlLoader};

use super::load::Scope;
use super::paths::Paths;
use super::plugins::Plugin;
use super::resolve::{Origin, Resolved};
use crate::model::{ComponentKind, HookStatus};

/// One skill, command or subagent file.
#[derive(Debug, Clone)]
pub struct Definition {
    pub kind: ComponentKind,
    /// The name it is invoked by.
    pub name: String,
    pub scope: Scope,
    pub path: PathBuf,
    /// The folder the file came from: the directory holding its `.claude/`, or the config
    /// directory for user files.
    pub folder: PathBuf,
    /// Parsed frontmatter; an empty object when the file has none.
    pub front: Value,
    /// Index of the definition with the same name that takes precedence.
    pub replaced_by: Option<usize>,
    /// True when a plugin ships it.
    pub plugin: bool,
}

impl Definition {
    /// The `hooks` event map, in the same shape as `hooks` in settings, with a subagent's
    /// `Stop` renamed to `SubagentStop` as Claude Code does.
    pub fn hooks(&self) -> Option<Value> {
        let events = self.front.get("hooks")?.as_object()?;
        let mut out = Map::new();
        for (event, groups) in events {
            let event = match (self.kind, event.as_str()) {
                (ComponentKind::Agent, "Stop") => "SubagentStop",
                (_, event) => event,
            };
            match (out.get_mut(event), groups) {
                (Some(Value::Array(have)), Value::Array(more)) => have.extend(more.clone()),
                _ => {
                    out.insert(event.to_string(), groups.clone());
                }
            }
        }
        Some(Value::Object(out))
    }

    /// Whether the hooks in its frontmatter run when it does.
    ///
    /// Hooks of a project subagent wait for trust in the folder the file came from; trust in
    /// a parent folder does not count.
    pub fn hook_status(&self, r: &Resolved) -> HookStatus {
        if self.replaced_by.is_some() {
            return HookStatus::Ignored(
                "a skill, command or subagent with the same name takes precedence".into(),
            );
        }
        if self.kind == ComponentKind::Agent && self.plugin {
            return HookStatus::Ignored("plugin subagents ignore hooks in frontmatter".into());
        }
        // Unverified: assumes disableAllHooks and allowManagedHooksOnly turn off frontmatter
        // hooks as they do settings hooks.
        let status = r.hook_status(if self.plugin {
            Origin::plugin(self.scope)
        } else {
            Origin::Settings(self.scope)
        });
        if self.kind == ComponentKind::Agent
            && self.scope.is_repo()
            && status == HookStatus::Active
            && !r.trusted_folder(&self.folder)
        {
            return HookStatus::AfterTrust;
        }
        status
    }
}

/// Every skill, command and agent in managed, user and project scope, with
/// those that a same-named one takes precedence over marked. Files that
/// can't be read go to `notes`.
pub fn discover(paths: &Paths, notes: &mut Vec<String>) -> Vec<Definition> {
    let managed = paths.managed_dir.join(".claude");
    let user = paths.config_dir.clone();
    let projects = project_folders(paths);
    let mut defs = Vec::new();
    let mut add = |kind, scope, folder: &Path, dir: &Path, defs: &mut Vec<Definition>| {
        for (path, name) in files(kind, dir) {
            if let Some(def) = read(kind, scope, folder, path, name, paths, notes) {
                defs.push(def);
            }
        }
    };

    // Skills and commands share one namespace: managed, then user, then
    // project skills; a skill takes precedence over a command.
    // Unverified: assumes the project skill closest to the working directory
    // wins, as it does for agents.
    add(
        ComponentKind::Skill,
        Scope::Managed,
        &paths.managed_dir,
        &managed.join("skills"),
        &mut defs,
    );
    add(
        ComponentKind::Skill,
        Scope::User,
        &user,
        &user.join("skills"),
        &mut defs,
    );
    for dir in &projects {
        add(
            ComponentKind::Skill,
            Scope::Project,
            dir,
            &dir.join(".claude/skills"),
            &mut defs,
        );
    }
    // Unverified: assumes project commands load from the same folders as
    // project skills.
    add(
        ComponentKind::Command,
        Scope::User,
        &user,
        &user.join("commands"),
        &mut defs,
    );
    for dir in &projects {
        add(
            ComponentKind::Command,
            Scope::Project,
            dir,
            &dir.join(".claude/commands"),
            &mut defs,
        );
    }
    // Agents: managed, then project (closest first), then user.
    add(
        ComponentKind::Agent,
        Scope::Managed,
        &paths.managed_dir,
        &managed.join("agents"),
        &mut defs,
    );
    for dir in &projects {
        add(
            ComponentKind::Agent,
            Scope::Project,
            dir,
            &dir.join(".claude/agents"),
            &mut defs,
        );
    }
    add(
        ComponentKind::Agent,
        Scope::User,
        &user,
        &user.join("agents"),
        &mut defs,
    );

    mark_replaced(&mut defs);
    defs
}

/// A plugin's skills (`skills/` plus manifest paths), commands and agents
/// (manifest paths, else `commands/` and `agents/`), named
/// `<plugin>:<name>`. Plugin agents ignore `hooks`.
pub fn plugin_definitions(
    r: &Resolved,
    plugin: &Plugin,
    notes: &mut Vec<String>,
) -> Vec<Definition> {
    let display = |p: &Path| r.paths.display(p);
    let scope = plugin.enabled_scope(r);
    let root = &plugin.root;
    let mut found: Vec<(ComponentKind, PathBuf, String)> = Vec::new();

    let mut skill_dirs = vec![root.join("skills")];
    skill_dirs.extend(
        plugin
            .manifest_paths("skills", &display, notes)
            .unwrap_or_default(),
    );
    for dir in skill_dirs {
        // A path can name one skill folder or a folder of skills.
        let skills = if dir.join("SKILL.md").is_file() {
            let name = dir.file_name().unwrap_or_default().to_string_lossy();
            vec![(dir.join("SKILL.md"), name.to_string())]
        } else {
            files(ComponentKind::Skill, &dir)
        };
        found.extend(
            skills
                .into_iter()
                .map(|(p, n)| (ComponentKind::Skill, p, n)),
        );
    }
    for (kind, key) in [
        (ComponentKind::Command, "commands"),
        (ComponentKind::Agent, "agents"),
    ] {
        let dirs = plugin
            .manifest_paths(key, &display, notes)
            .unwrap_or_else(|| vec![root.join(key)]);
        for path in dirs {
            if is_markdown(&path) {
                let name = path.file_stem().unwrap_or_default().to_string_lossy();
                found.push((kind, path.clone(), name.to_string()));
            } else {
                found.extend(files(kind, &path).into_iter().map(|(p, n)| (kind, p, n)));
            }
        }
    }

    let mut defs = Vec::new();
    for (kind, path, name) in found {
        if defs.iter().any(|d: &Definition| d.path == path) {
            continue;
        }
        if let Some(mut def) = read(kind, scope, root, path, name, &r.paths, notes) {
            def.name = format!("{}:{}", plugin.name(), def.name);
            def.plugin = true;
            defs.push(def);
        }
    }
    mark_replaced(&mut defs);
    defs
}

/// The project folder and each parent up to the repository root, closest
/// first. A folder whose `.claude` is the user config directory is left out.
fn project_folders(paths: &Paths) -> Vec<PathBuf> {
    let root = paths.repo_root();
    let mut out = Vec::new();
    for dir in paths.project.ancestors() {
        if dir.join(".claude") != paths.config_dir {
            out.push(dir.to_path_buf());
        }
        if dir == root {
            break;
        }
    }
    out
}

/// Files of `kind` under `dir`, sorted, with the name each is invoked by.
fn files(kind: ComponentKind, dir: &Path) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    match kind {
        ComponentKind::Skill => {
            for sub in sorted(dir).into_iter().filter(|p| p.is_dir()) {
                let file = sub.join("SKILL.md");
                if file.is_file() {
                    let name = sub.file_name().unwrap_or_default().to_string_lossy();
                    out.push((file, name.to_string()));
                }
            }
        }
        // Commands in subdirectories are namespaced: `ops/deploy.md` is
        // `ops:deploy`.
        ComponentKind::Command => commands(dir, "", &mut out, 0),
        ComponentKind::Agent => {
            for file in sorted(dir).into_iter().filter(|p| is_markdown(p)) {
                let name = file.file_stem().unwrap_or_default().to_string_lossy();
                out.push((file.clone(), name.to_string()));
            }
        }
    }
    out
}

/// Symlinked folders are not followed, so a repository can't make the walk
/// loop or fan out.
fn commands(dir: &Path, prefix: &str, out: &mut Vec<(PathBuf, String)>, depth: usize) {
    if depth > 8 {
        return;
    }
    for path in sorted(dir) {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let link = path.symlink_metadata().is_ok_and(|m| m.is_symlink());
        if path.is_dir() && !link {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            commands(&path, &format!("{prefix}{name}:"), out, depth + 1);
        } else if is_markdown(&path) {
            out.push((path.clone(), format!("{prefix}{stem}")));
        }
    }
}

fn is_markdown(path: &Path) -> bool {
    path.is_file() && path.extension().is_some_and(|e| e == "md")
}

fn sorted(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    paths.sort();
    paths
}

fn read(
    kind: ComponentKind,
    scope: Scope,
    folder: &Path,
    path: PathBuf,
    name: String,
    paths: &Paths,
    notes: &mut Vec<String>,
) -> Option<Definition> {
    let text = match read_head(&path) {
        Ok(t) => t,
        Err(e) => {
            notes.push(format!("{} is unreadable ({e})", paths.display(&path)));
            return None;
        }
    };
    let (front, skipped) = match split_frontmatter(&text) {
        Some(yaml) => parse_yaml(yaml),
        None => (Value::Object(Map::new()), Vec::new()),
    };
    if !skipped.is_empty() {
        notes.push(format!(
            "{} has frontmatter that is not valid YAML, so these fields are not read: {}",
            paths.display(&path),
            skipped.join(", ")
        ));
    }
    // Commands take their name from the path; skills and agents can set one.
    let name = match (kind, front.get("name").and_then(Value::as_str)) {
        (ComponentKind::Command, _) | (_, None) => name,
        (_, Some(set)) => set.to_string(),
    };
    Some(Definition {
        kind,
        name,
        scope,
        path,
        folder: folder.to_path_buf(),
        front,
        replaced_by: None,
        plugin: false,
    })
}

/// The first 256 KiB of a file, which holds any frontmatter.
fn read_head(path: &Path) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(256 * 1024)
        .read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Mark each definition that an earlier one of the same name takes
/// precedence over. `defs` is in precedence order within each namespace.
fn mark_replaced(defs: &mut [Definition]) {
    for i in 0..defs.len() {
        let winner = defs[..i].iter().position(|d| {
            d.name == defs[i].name
                && d.replaced_by.is_none()
                && matches!(
                    (d.kind, defs[i].kind),
                    (ComponentKind::Agent, ComponentKind::Agent)
                        | (
                            ComponentKind::Skill,
                            ComponentKind::Skill | ComponentKind::Command
                        )
                )
        });
        defs[i].replaced_by = winner;
    }
}

/// The text between a leading `---` line and the next `---` line.
fn split_frontmatter(text: &str) -> Option<&str> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    let first = lines.next()?;
    if first.trim_end() != "---" {
        return None;
    }
    let start = first.len();
    let mut end = start;
    for line in lines {
        if line.trim_end() == "---" {
            return Some(&text[start..end]);
        }
        end += line.len();
    }
    None
}

/// Parse frontmatter into a JSON object. When the whole block is not valid
/// YAML, each top-level key is parsed on its own, so a stray `: ` in a
/// description does not hide the other fields; the keys that still fail are
/// returned.
///
/// Unverified: Claude Code's own parser may read malformed frontmatter
/// differently.
fn parse_yaml(yaml: &str) -> (Value, Vec<String>) {
    if let Ok(docs) = YamlLoader::load_from_str(yaml) {
        let front = match docs.first().map(|d| to_json(d, 0)) {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        return (Value::Object(front), Vec::new());
    }
    let mut front = Map::new();
    let mut skipped = Vec::new();
    for block in top_level_blocks(yaml) {
        match YamlLoader::load_from_str(block).ok().as_deref() {
            Some([doc]) => {
                if let Value::Object(m) = to_json(doc, 0) {
                    front.extend(m);
                }
            }
            _ => {
                let key = block.split(':').next().unwrap_or(block).trim();
                skipped.push(key.to_string());
            }
        }
    }
    (Value::Object(front), skipped)
}

/// Split YAML into blocks that each start with a line at column zero.
fn top_level_blocks(yaml: &str) -> Vec<&str> {
    let mut starts: Vec<usize> = Vec::new();
    let mut pos = 0;
    for line in yaml.split_inclusive('\n') {
        let first = line.chars().next();
        if first.is_some_and(|c| !c.is_whitespace() && c != '#') {
            starts.push(pos);
        }
        pos += line.len();
    }
    starts
        .iter()
        .enumerate()
        .map(|(i, &s)| &yaml[s..starts.get(i + 1).copied().unwrap_or(yaml.len())])
        .collect()
}

/// YAML to JSON. Aliases, which the parser leaves unresolved, and anything
/// nested deeper than 64 levels become `null`.
fn to_json(y: &Yaml, depth: usize) -> Value {
    if depth > 64 {
        return Value::Null;
    }
    match y {
        Yaml::String(s) => Value::String(s.clone()),
        Yaml::Integer(i) => Value::from(*i),
        Yaml::Real(s) => s
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map_or_else(|| Value::String(s.clone()), Value::Number),
        Yaml::Boolean(b) => Value::Bool(*b),
        Yaml::Array(items) => Value::Array(items.iter().map(|v| to_json(v, depth + 1)).collect()),
        Yaml::Hash(map) => Value::Object(
            map.iter()
                .filter_map(|(k, v)| Some((key(k)?, to_json(v, depth + 1))))
                .collect(),
        ),
        Yaml::Alias(_) | Yaml::Null | Yaml::BadValue => Value::Null,
    }
}

fn key(k: &Yaml) -> Option<String> {
    match k {
        Yaml::String(s) | Yaml::Real(s) => Some(s.clone()),
        Yaml::Integer(i) => Some(i.to_string()),
        Yaml::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_frontmatter() {
        assert_eq!(split_frontmatter("---\na: 1\n---\nbody"), Some("a: 1\n"));
        assert_eq!(
            split_frontmatter("---\r\na: 1\r\n---\r\n"),
            Some("a: 1\r\n")
        );
        assert_eq!(split_frontmatter("# title\n---\na: 1\n---\n"), None);
        assert_eq!(split_frontmatter("---\na: 1\n"), None);
    }

    #[test]
    fn keeps_valid_fields_when_one_line_is_not_yaml() {
        let yaml = "name: x\ndescription: Deploy: then check\nallowed-tools: Bash(git *)\nhooks:\n  Stop:\n    - hooks:\n        - command: ls\n";
        let (front, skipped) = parse_yaml(yaml);
        assert_eq!(skipped, ["description"]);
        assert_eq!(
            front,
            json!({
                "name": "x",
                "allowed-tools": "Bash(git *)",
                "hooks": {"Stop": [{"hooks": [{"command": "ls"}]}]}
            })
        );
    }
}
