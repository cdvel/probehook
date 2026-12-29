//! The shell Codex runs hooks with.
//!
//! Codex takes the login shell from the password database (not `$SHELL`). When that is zsh,
//! bash, sh or PowerShell it uses it; for any other shell, such as fish, it looks for bash
//! and then zsh (zsh first on macOS), and falls back to `/bin/sh`. Hooks run as
//! `<shell> -c <command>`, not as a login shell.
//!
//! Source: `codex-rs/shell-command/src/shell_detect.rs` (`default_user_shell_from_path`,
//! `get_shell_path`), `codex-rs/core/src/shell.rs` (`derive_exec_args`) and
//! `codex-rs/core/src/session/mod.rs` (`build_hooks_config`).

use crate::run::{Shell, find_in_path};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Zsh,
    Bash,
    Sh,
    PowerShell,
}

impl Kind {
    /// The kind of shell at `path`, from its file name without the extension.
    fn of(path: &Path) -> Option<Self> {
        match path.file_stem()?.to_str()? {
            "zsh" => Some(Kind::Zsh),
            "bash" => Some(Kind::Bash),
            "sh" => Some(Kind::Sh),
            "pwsh" | "powershell" => Some(Kind::PowerShell),
            _ => None,
        }
    }

    /// Names to look for on `PATH`, then absolute paths to try.
    fn candidates(self) -> (&'static [&'static str], &'static [&'static str]) {
        match self {
            Kind::Zsh => (&["zsh"], &["/bin/zsh"]),
            Kind::Bash => (&["bash"], &["/bin/bash", "/usr/bin/bash"]),
            Kind::Sh => (&["sh"], &["/bin/sh"]),
            Kind::PowerShell => (&["pwsh", "powershell"], &["/usr/local/bin/pwsh"]),
        }
    }

    fn shell(self, program: PathBuf) -> Shell {
        let args: &[&str] = match self {
            Kind::PowerShell => &["-NoProfile", "-Command"],
            _ => &["-c"],
        };
        Shell {
            program,
            args: args.iter().map(|a| a.to_string()).collect(),
        }
    }
}

/// The shell of a Codex session started by the current user.
pub fn session_shell() -> Shell {
    choose(login_shell().as_deref(), cfg!(target_os = "macos"), &locate)
}

/// Codex's choice for a login shell, with `locate` finding an installed shell of a kind.
fn choose(login: Option<&Path>, macos: bool, locate: &dyn Fn(Kind) -> Option<PathBuf>) -> Shell {
    if let Some((path, kind)) = login.and_then(|p| Some((p, Kind::of(p)?))) {
        if path.is_file() {
            return kind.shell(path.to_path_buf());
        }
        if let Some(found) = locate(kind) {
            return kind.shell(found);
        }
    }
    let order = if macos {
        [Kind::Zsh, Kind::Bash]
    } else {
        [Kind::Bash, Kind::Zsh]
    };
    order
        .into_iter()
        .find_map(|kind| Some(kind.shell(locate(kind)?)))
        .unwrap_or_else(|| Kind::Sh.shell("/bin/sh".into()))
}

fn locate(kind: Kind) -> Option<PathBuf> {
    let (names, fallbacks) = kind.candidates();
    names.iter().find_map(|n| find_in_path(n)).or_else(|| {
        fallbacks
            .iter()
            .map(PathBuf::from)
            .find(|path| path.is_file())
    })
}

/// The current user's shell in the password database: `id -P` on macOS, `getent passwd`
/// elsewhere, or `/etc/passwd` where `getent` is missing.
fn login_shell() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        return shell_field(&stdout("id", &["-P"])?);
    }
    let uid = stdout("id", &["-u"])?;
    let uid = uid.trim();
    let entry = stdout("getent", &["passwd", uid]).or_else(|| {
        let text = std::fs::read_to_string("/etc/passwd").ok()?;
        text.lines()
            .find(|l| l.split(':').nth(2) == Some(uid))
            .map(str::to_string)
    })?;
    shell_field(&entry)
}

/// The last field of a password database line.
fn shell_field(entry: &str) -> Option<PathBuf> {
    let shell = entry.trim().rsplit(':').next()?;
    shell.starts_with('/').then(|| PathBuf::from(shell))
}

fn stdout(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    (out.status.success() && !text.trim().is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(kind: Kind) -> Option<PathBuf> {
        Some(PathBuf::from(format!("/found/{}", kind.candidates().0[0])))
    }

    fn program(login: Option<&str>, macos: bool) -> String {
        let shell = choose(login.map(Path::new), macos, &all);
        shell.program.display().to_string()
    }

    #[test]
    fn a_supported_login_shell_is_used() {
        assert_eq!(program(Some("/bin/sh"), false), "/bin/sh");
        assert_eq!(program(Some("/gone/zsh"), false), "/found/zsh");
    }

    #[test]
    fn other_login_shells_fall_back_to_bash_or_zsh() {
        assert_eq!(program(Some("/usr/bin/fish"), false), "/found/bash");
        assert_eq!(program(Some("/usr/bin/fish"), true), "/found/zsh");
        assert_eq!(program(None, false), "/found/bash");
        let none = choose(None, false, &|_| None);
        assert_eq!(none.program, Path::new("/bin/sh"));
        assert_eq!(none.args, ["-c"]);
    }

    #[test]
    fn powershell_gets_its_own_arguments() {
        let shell = choose(Some(Path::new("/gone/pwsh")), false, &all);
        assert_eq!(shell.args, ["-NoProfile", "-Command"]);
    }

    #[test]
    fn reads_the_shell_from_a_passwd_line() {
        let linux = "u:x:1000:1000::/home/u:/usr/bin/fish\n";
        assert_eq!(shell_field(linux), Some("/usr/bin/fish".into()));
        let macos = "u:********:501:20::0:0:U:/Users/u:/bin/zsh\n";
        assert_eq!(shell_field(macos), Some("/bin/zsh".into()));
        assert_eq!(shell_field("u:x:1:1::/:"), None);
    }
}
