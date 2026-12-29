//! Hook discovery against fixture trees. Each case under `tests/fixtures/discovery/` holds
//! `home/`, `project/` and an optional `managed/` tree. In every `.json` file `$PROJECT` and
//! `$HOME` become the copied project and home paths.

use std::fs;
use std::path::{Path, PathBuf};

use probehook::claude::discover::{Discovery, Options, discover};
use probehook::model::{Component, ComponentKind, Handler, Hook, HookStatus, Scope};

struct Case {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    found: Discovery,
}

impl Case {
    fn load(name: &str) -> Self {
        Self::load_in(name, "", |_| {})
    }

    /// Load a case with the session started in `subdir` of the project, after `edit` changes
    /// the copied tree.
    fn load_in(name: &str, subdir: &str, edit: impl Fn(&Path)) -> Self {
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/discovery")
            .join(name);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home = root.join("home");
        let project = root.join("project");
        copy_dir(&src, &root, &home, &project);
        // A repository root, so local settings and trust resolve at the project.
        fs::create_dir_all(project.join(".git")).unwrap();
        fs::create_dir_all(&home).unwrap();
        edit(&root);
        let start = project.join(subdir);
        fs::create_dir_all(&start).unwrap();

        let found = discover(&Options {
            project: start,
            home: Some(home.clone()),
            config_dir: Some(home.join(".claude")),
            managed_dir: Some(root.join("managed")),
        })
        .unwrap();
        Case {
            _tmp: tmp,
            root,
            found,
        }
    }

    fn hooks(&self) -> &[Hook] {
        &self.found.hooks
    }

    /// The one hook whose command (or handler type) contains `needle`.
    fn hook(&self, needle: &str) -> &Hook {
        let matches: Vec<&Hook> = self
            .hooks()
            .iter()
            .filter(|h| match &h.handler {
                Handler::Command(c) => c.contains(needle),
                Handler::Other(t) => t == needle,
            })
            .collect();
        assert_eq!(matches.len(), 1, "hooks matching {needle:?}: {matches:#?}");
        matches[0]
    }

    /// `path` relative to the temp root, for stable assertions.
    fn rel(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .display()
            .to_string()
    }

    fn env<'a>(&self, hook: &'a Hook, key: &str) -> Option<&'a str> {
        hook.env
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    fn has_note(&self, needle: &str) -> bool {
        self.found.notes.iter().any(|n| n.contains(needle))
    }
}

fn copy_dir(from: &Path, to: &Path, home: &Path, project: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest, home, project);
        } else if dest.extension().is_some_and(|e| e == "json") {
            let text = fs::read_to_string(entry.path()).unwrap();
            let text = text
                .replace("$PROJECT", project.to_str().unwrap())
                .replace("$HOME", home.to_str().unwrap());
            fs::write(dest, text).unwrap();
        } else {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

#[test]
fn user_project_and_local_hooks_merge() {
    let c = Case::load("merge");

    let user = c.hook("user-guard.sh");
    assert_eq!(
        user.scope,
        Scope::User,
        "the duplicate in project is dropped"
    );
    assert_eq!(user.event, "PreToolUse");
    assert_eq!(user.matcher.as_deref(), Some("Bash"));
    assert_eq!(user.timeout, Some(5));
    assert_eq!(user.status, HookStatus::Active);
    assert_eq!(c.rel(&user.source), "home/.claude/settings.json");

    let project = c.hook("block-rm.sh");
    assert_eq!(project.scope, Scope::Project);
    assert_eq!(project.if_rule.as_deref(), Some("Bash(rm *)"));
    assert!(project.on_failure_block);
    assert_eq!(project.status, HookStatus::Active, "the folder is trusted");
    let dir = c.root.join("project").display().to_string();
    assert_eq!(c.env(project, "CLAUDE_PROJECT_DIR"), Some(dir.as_str()));

    let local = c.hook("fmt.js");
    assert_eq!(local.scope, Scope::Local);
    assert_eq!(local.event, "PostToolUse");
    assert_eq!(
        local.handler,
        Handler::Command(r#"node "${CLAUDE_PROJECT_DIR}"/fmt.js --fix"#.into())
    );
    assert_eq!(c.rel(&local.source), "project/.claude/settings.local.json");

    let prompt = c.hook("prompt");
    assert_eq!(prompt.event, "Stop");
    assert_eq!(prompt.matcher, None);
    assert_eq!(prompt.status, HookStatus::Active);

    let stop = c.hook("notify.sh");
    assert!(matches!(&stop.status, HookStatus::Ignored(why) if why.contains("`if`")));

    assert_eq!(c.hooks().len(), 5);
}

#[test]
fn plugin_hooks_get_the_plugin_root() {
    let c = Case::load("plugin");
    let plugin_root = c.root.join("home/.claude/plugins/cache/market/guard/1.0.0");

    let guard = c.hook("guard.sh");
    assert_eq!(guard.scope, Scope::Plugin("guard@market".into()));
    assert_eq!(
        guard.handler,
        Handler::Command(r#""${CLAUDE_PLUGIN_ROOT}"/guard.sh"#.into()),
        "the placeholder is left for the shell"
    );
    assert_eq!(guard.timeout, Some(10));
    assert_eq!(guard.status, HookStatus::Active);
    let root = plugin_root.display().to_string();
    assert_eq!(c.env(guard, "CLAUDE_PLUGIN_ROOT"), Some(root.as_str()));
    let data = c.root.join("home/.claude/plugins/data/guard-market");
    let data = data.display().to_string();
    assert_eq!(c.env(guard, "CLAUDE_PLUGIN_DATA"), Some(data.as_str()));
    assert!(c.env(guard, "CLAUDE_PROJECT_DIR").is_some());
    assert_eq!(
        c.rel(&guard.source),
        c.rel(&plugin_root.join("hooks/hooks.json"))
    );

    let http = c.hook("http");
    assert_eq!(http.scope, Scope::Plugin("guard@market".into()));

    let start = c.hook("start.js");
    assert_eq!(start.event, "SessionStart");
    assert_eq!(
        c.rel(&start.source),
        c.rel(&plugin_root.join(".claude-plugin/plugin.json"))
    );

    assert_eq!(c.hooks().len(), 3, "off@market is disabled");
}

#[test]
fn enabled_plugin_that_is_not_installed_is_noted() {
    let c = Case::load("plugin");
    assert!(
        c.has_note("gone@market is enabled in ~/.claude/settings.json but not installed"),
        "{:#?}",
        c.found.notes
    );
    assert!(!c.has_note("off@market"));
}

#[test]
fn managed_disable_all_hooks_turns_off_managed_hooks_too() {
    let c = Case::load("managed-disable");
    assert_eq!(c.hooks().len(), 2);
    for h in c.hooks() {
        assert_eq!(
            h.status,
            HookStatus::Ignored("disableAllHooks is set in managed settings".into())
        );
    }
    assert!(c.has_note("so no hooks run"), "{:#?}", c.found.notes);
}

#[test]
fn user_disable_all_hooks_keeps_managed_hooks() {
    let c = Case::load("user-disable");
    assert_eq!(c.hook("/opt/policy/guard.sh").status, HookStatus::Active);
    assert_eq!(c.hook("/opt/policy/guard.sh").scope, Scope::Managed);
    assert_eq!(
        c.hook("user-guard.sh").status,
        HookStatus::Ignored("disableAllHooks is set in user settings".into())
    );
    assert!(
        c.has_note("disableAllHooks is set in ~/.claude/settings.json, so only managed hooks run"),
        "{:#?}",
        c.found.notes
    );
}

#[test]
fn allow_managed_hooks_only_keeps_managed_and_force_enabled_plugins() {
    let c = Case::load("managed-only");
    let ignored = HookStatus::Ignored("allowManagedHooksOnly is set in managed settings".into());
    assert_eq!(c.hook("/opt/policy/guard.sh").status, HookStatus::Active);
    assert_eq!(c.hook("forced.sh").status, HookStatus::Active);
    assert_eq!(
        c.hook("forced.sh").scope,
        Scope::Plugin("forced@market".into())
    );
    assert_eq!(c.hook("user-guard.sh").status, ignored);
    let plugin = c
        .hooks()
        .iter()
        .find(|h| h.scope == Scope::Plugin("guard@market".into()))
        .unwrap();
    assert_eq!(plugin.status, ignored);
    assert!(c.has_note("allowManagedHooksOnly is set in"));
}

#[test]
fn untrusted_project_hooks_wait_for_trust() {
    let c = Case::load("untrusted");
    assert_eq!(c.hook("user-guard.sh").status, HookStatus::Active);
    assert_eq!(
        c.hook(".claude/hooks/guard.sh").status,
        HookStatus::AfterTrust
    );
    let local = c.hook("local-guard.sh");
    assert_eq!(local.scope, Scope::Local);
    assert_eq!(local.status, HookStatus::AfterTrust);
    assert_eq!(local.matcher.as_deref(), Some("*"));
}

/// The skill, command or subagent a hook is limited to.
fn limit(hook: &Hook) -> (ComponentKind, &str) {
    let Component { kind, name } = hook.only_in.as_ref().expect("a component");
    (*kind, name)
}

#[test]
fn frontmatter_hooks_belong_to_their_component() {
    let c = Case::load("frontmatter");
    assert!(c.found.notes.iter().all(|n| !n.contains("not read yet")));

    let policy = c.hook("managed-policy.sh");
    assert_eq!(policy.scope, Scope::Managed);
    assert_eq!(limit(policy), (ComponentKind::Skill, "policy"));

    let release = c.hook("project-release.sh");
    assert_eq!(release.scope, Scope::Project);
    assert_eq!(release.event, "PreToolUse");
    assert_eq!(release.matcher.as_deref(), Some("Bash"));
    assert_eq!(limit(release), (ComponentKind::Skill, "release"));
    assert_eq!(release.status, HookStatus::Active);
    assert!(!release.runs_all_session(), "only while the skill runs");
    assert!(c.env(release, "CLAUDE_PROJECT_DIR").is_some());

    // Named by its path; `name` in a command's frontmatter doesn't count.
    let command = c.hook("project-command.sh");
    assert_eq!(limit(command), (ComponentKind::Command, "ops:shell"));
}

#[test]
fn frontmatter_precedence_differs_for_skills_and_subagents() {
    let c = Case::load("frontmatter");
    let replaced = |h: &Hook| matches!(&h.status, HookStatus::Ignored(why) if why.contains("takes precedence"));

    // The user skill wins, though its description isn't valid YAML.
    assert_eq!(c.hook("user-deploy.sh").status, HookStatus::Active);
    assert!(replaced(c.hook("project-deploy.sh")));
    assert!(c.has_note("these fields are not read: description"));

    // The project subagent wins, and its Stop hook runs on SubagentStop.
    let agent = c.hook("project-reviewer.sh");
    assert_eq!(limit(agent), (ComponentKind::Agent, "reviewer"));
    assert_eq!(agent.event, "SubagentStop");
    assert_eq!(agent.status, HookStatus::Active);
    assert!(replaced(c.hook("user-reviewer.sh")));
}

#[test]
fn plugin_skills_have_hooks_and_plugin_subagents_do_not() {
    let c = Case::load("frontmatter");
    let scan = c.hook("plugin-scan.sh");
    assert_eq!(scan.scope, Scope::Plugin("kit@market".into()));
    assert_eq!(limit(scan), (ComponentKind::Skill, "kit:scan"));
    assert_eq!(scan.status, HookStatus::Active);
    assert!(c.env(scan, "CLAUDE_PLUGIN_ROOT").is_some());
    assert!(matches!(
        &c.hook("plugin-helper.sh").status,
        HookStatus::Ignored(why) if why.contains("plugin subagents ignore hooks")
    ));
}

#[test]
fn frontmatter_is_read_from_parent_folders_up_to_the_repository_root() {
    let c = Case::load_in("frontmatter", "crates/core", |root| {
        // Not part of the repository, so not read.
        let above = root.join(".claude/skills/above");
        fs::create_dir_all(&above).unwrap();
        fs::copy(
            root.join("project/.claude/skills/release/SKILL.md"),
            above.join("SKILL.md"),
        )
        .unwrap();
    });
    let release = c.hook("project-release.sh");
    assert_eq!(
        c.rel(&release.source),
        "project/.claude/skills/release/SKILL.md"
    );
    assert_eq!(release.status, HookStatus::Active);
}

#[test]
fn project_subagent_hooks_need_the_folder_itself_trusted() {
    // Outside a repository, trust in the parent covers settings and skills but not subagents.
    let c = Case::load_in("frontmatter", "", |root| {
        fs::remove_dir(root.join("project/.git")).unwrap();
        let state = format!(
            r#"{{"projects": {{"{}": {{"hasTrustDialogAccepted": true}}}}}}"#,
            root.display()
        );
        fs::write(root.join("home/.claude/.claude.json"), state).unwrap();
    });
    assert_eq!(c.hook("project-release.sh").status, HookStatus::Active);
    assert_eq!(c.hook("project-reviewer.sh").status, HookStatus::AfterTrust);
}

#[test]
fn policy_flags_turn_off_frontmatter_hooks() {
    let with_managed = |settings: &'static str| {
        Case::load_in("frontmatter", "", move |root| {
            fs::write(root.join("managed/managed-settings.json"), settings).unwrap();
        })
    };
    let c = with_managed(r#"{"allowManagedHooksOnly": true}"#);
    assert_eq!(c.hook("managed-policy.sh").status, HookStatus::Active);
    for name in ["project-release.sh", "user-deploy.sh", "plugin-scan.sh"] {
        assert!(!c.hook(name).status.runs(), "{name}");
    }
    let c = with_managed(r#"{"disableAllHooks": true}"#);
    assert!(c.hooks().iter().all(|h| !h.status.runs()));
}

#[test]
fn plugins_the_repository_provides_load_in_place() {
    let c = Case::load("repo-plugins");

    let lint = c.hook("lint-guard.sh");
    assert_eq!(lint.scope, Scope::Plugin("lint@team".into()));
    assert_eq!(lint.status, HookStatus::Active);
    let root = c.root.join("project/plugins/lint").display().to_string();
    assert_eq!(c.env(lint, "CLAUDE_PLUGIN_ROOT"), Some(root.as_str()));

    let helper = c.hook("helper-guard.sh");
    assert_eq!(helper.scope, Scope::Plugin("helper@skills-dir".into()));
    assert_eq!(helper.status, HookStatus::Active);
    assert!(helper.runs_all_session());
    let scan = c.hook("helper-scan.sh");
    assert_eq!(limit(scan), (ComponentKind::Skill, "helper:scan"));

    let mine = c.hook("mine-guard.sh");
    assert_eq!(mine.scope, Scope::Plugin("mine@skills-dir".into()));

    // Neither is on disk: one marketplace is remote, the other lists a remote plugin.
    assert!(c.has_note("Plugin deploy@remote is enabled from marketplace remote"));
    assert!(c.has_note("github acme/claude-plugins"));
    assert!(c.has_note("Plugin ext@team is enabled from marketplace team"));
    assert_eq!(c.hooks().len(), 4);
}

#[test]
fn a_file_marketplace_resolves_to_its_root() {
    let c = Case::load_in("repo-plugins", "", |root| {
        let settings = r#"{
            "extraKnownMarketplaces": {"team": {"source": {
                "source": "file", "path": ".claude-plugin/marketplace.json"}}},
            "enabledPlugins": {"lint@team": true}
        }"#;
        fs::write(root.join("project/.claude/settings.json"), settings).unwrap();
    });
    assert_eq!(c.hook("lint-guard.sh").status, HookStatus::Active);
}

#[test]
fn repository_plugins_wait_for_trust_and_user_ones_do_not() {
    let c = Case::load_in("repo-plugins", "", |root| {
        // A relocated state file that trusts nothing.
        fs::write(root.join("home/.claude/.claude.json"), "{}").unwrap();
    });
    for name in ["lint-guard.sh", "helper-guard.sh", "helper-scan.sh"] {
        assert_eq!(c.hook(name).status, HookStatus::AfterTrust, "{name}");
    }
    assert_eq!(c.hook("mine-guard.sh").status, HookStatus::Active);
}

#[test]
fn skills_directory_plugins_of_parent_folders_are_not_read() {
    let c = Case::load_in("repo-plugins", "sub", |_| {});
    let helper = Scope::Plugin("helper@skills-dir".into());
    assert!(c.hooks().iter().all(|h| h.scope != helper));
    assert_eq!(c.hook("mine-guard.sh").status, HookStatus::Active);
}

#[test]
fn managed_marketplace_lists_block_repository_plugins() {
    let with_managed = |settings: &'static str| {
        Case::load_in("repo-plugins", "", move |root| {
            fs::create_dir_all(root.join("managed")).unwrap();
            fs::write(root.join("managed/managed-settings.json"), settings).unwrap();
        })
    };
    let ignored =
        |h: &Hook, key: &str| matches!(&h.status, HookStatus::Ignored(why) if why.contains(key));

    // An empty allowlist allows nothing.
    let c = with_managed(r#"{"strictKnownMarketplaces": []}"#);
    assert!(c.has_note("strictKnownMarketplaces doesn't allow this marketplace"));
    for name in ["helper-guard.sh", "helper-scan.sh", "mine-guard.sh"] {
        assert!(ignored(c.hook(name), "strictKnownMarketplaces"), "{name}");
    }
    assert_eq!(c.hooks().len(), 3, "lint@team doesn't load");

    let c = with_managed(r#"{"blockedMarketplaces": [{"source": "skills-dir"}]}"#);
    assert!(ignored(c.hook("mine-guard.sh"), "blockedMarketplaces"));
    assert_eq!(c.hook("lint-guard.sh").status, HookStatus::Active);
}

#[test]
fn enabled_plugins_can_turn_a_skills_directory_plugin_off() {
    let c = Case::load_in("repo-plugins", "", |root| {
        let settings = r#"{"enabledPlugins": {"mine@skills-dir": false}}"#;
        fs::write(root.join("home/.claude/settings.json"), settings).unwrap();
    });
    assert!(!c.hook("mine-guard.sh").status.runs());
}
