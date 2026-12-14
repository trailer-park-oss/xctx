//! The zsh setup of every xctx terminal: which plugins load, written as the startup files zsh reads.
//!
//! [`prepare`] reads `plugins.yml` and writes a `ZDOTDIR` the app points its shell at, so the shell loads the
//! app's plugins and never the user's own `~/.zshrc` or `~/.zprofile`. Nothing outside the app's data directory
//! is written, except by [`install_skills`], which puts the bundled agent skills into the agents' own folders.

#![warn(missing_docs)]

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The file that lists the plugins, in the data directory (the user's copy) or the bundled `shell` directory.
const CONFIG_FILE: &str = "plugins.yml";

/// Why the shell setup could not be made.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file or folder could not be read or created.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// `plugins.yml` is not valid: bad YAML, or a field that does not exist.
    #[error("{path}: {message}")]
    Config {
        /// The file.
        path: PathBuf,
        /// What is wrong, with the line.
        message: String,
    },
    /// A plugin name that is not a plain folder name (letters, digits, `-`, `_` and `.`).
    #[error("plugin name {0:?} is not a plain name")]
    PluginName(String),
    /// A startup file could not be written.
    #[error(transparent)]
    Write(#[from] xctx_core::Error),
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    plugins: Vec<Plugin>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plugin {
    name: String,
    #[serde(default = "enabled_by_default")]
    enabled: bool,
}

fn enabled_by_default() -> bool {
    true
}

/// The directory of the app's bundled shell files (`plugins.yml` and `plugins/`): `Contents/Resources/shell`
/// next to the running binary, or in a debug build the `shell` directory of the repository. `None` when there
/// is none.
pub fn bundled_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let bundled = exe.parent()?.parent()?.join("Resources").join("shell");
    if bundled.is_dir() {
        return Some(bundled);
    }
    if cfg!(debug_assertions) {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shell");
        return repo.is_dir().then_some(repo);
    }
    None
}

/// Writes the startup files into `data_dir` and returns the directory to give the shell as `ZDOTDIR`.
///
/// The plugins come from `data_dir/plugins.yml` when it exists, else from `bundled/plugins.yml`, else there
/// are none. Each enabled plugin `name` is loaded from `bundled/plugins/name/name.plugin.zsh`; one whose file
/// is missing is skipped by the shell. The files are rewritten on every call, so edits to `plugins.yml` apply
/// to the next terminal.
pub fn prepare(data_dir: &Path, bundled: Option<&Path>) -> Result<PathBuf, Error> {
    let user = data_dir.join(CONFIG_FILE);
    let config_path = if user.is_file() {
        Some(user)
    } else {
        bundled
            .map(|dir| dir.join(CONFIG_FILE))
            .filter(|path| path.is_file())
    };
    let config = match &config_path {
        Some(path) => read_config(path)?,
        None => Config::default(),
    };

    let zdotdir = data_dir.join("zdotdir");
    fs::create_dir_all(&zdotdir).map_err(|source| Error::Io {
        path: zdotdir.clone(),
        source,
    })?;
    xctx_core::store::write_atomic(&zdotdir.join(".zprofile"), zprofile(bundled).as_bytes())?;
    let zshrc = zshrc(&config, bundled)?;
    xctx_core::store::write_atomic(&zdotdir.join(".zshrc"), zshrc.as_bytes())?;
    Ok(zdotdir)
}

/// The folders in the user's home that hold a coding agent's settings; each takes skills in its `skills` folder.
const AGENT_DIRS: [&str; 5] = [".claude", ".cursor", ".codex", ".copilot", ".agents"];

/// The file in an installed skill that holds a copy of the `SKILL.md` xctx wrote, to tell later whether the
/// user has edited it.
const INSTALLED_MARK: &str = ".xctx-skill";

/// Installs every skill in `bundled/skills` into the `skills` folder of each coding agent whose folder exists in
/// `home` (`~/.claude`, `~/.cursor`, `~/.codex`, `~/.copilot`, `~/.agents`). A folder for an agent that is not
/// there is never created.
///
/// A skill that is not installed yet is copied in. One xctx installed earlier and the user has not edited is
/// replaced when the bundled one changed. Anything else, such as a skill the user installed or edited
/// themselves, is left alone. Every agent is tried; the first failure is returned.
pub fn install_skills(bundled: &Path, home: &Path) -> Result<(), Error> {
    let skills = bundled.join("skills");
    let Ok(entries) = fs::read_dir(&skills) else {
        return Ok(());
    };
    let sources: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.join("SKILL.md").is_file())
        .collect();
    let mut first_error = None;
    for agent in AGENT_DIRS {
        if !home.join(agent).is_dir() {
            continue;
        }
        for source in &sources {
            let Some(name) = source.file_name() else {
                continue;
            };
            let target = home.join(agent).join("skills").join(name);
            if let Err(e) = install_skill(source, &target)
                && first_error.is_none()
            {
                first_error = Some(e);
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn install_skill(source: &Path, target: &Path) -> Result<(), Error> {
    let bundled_skill = read(&source.join("SKILL.md"))?;
    if target.exists() {
        let mark = target.join(INSTALLED_MARK);
        let untouched = mark.is_file()
            && matches!(
                (fs::read(&mark), fs::read(target.join("SKILL.md"))),
                (Ok(marked), Ok(current)) if marked == current
            );
        if !untouched || fs::read(&mark).is_ok_and(|marked| marked == bundled_skill) {
            return Ok(());
        }
    }
    copy_tree(source, target)?;
    xctx_core::store::write_atomic(&target.join(INSTALLED_MARK), &bundled_skill)?;
    Ok(())
}

fn copy_tree(source: &Path, target: &Path) -> Result<(), Error> {
    fs::create_dir_all(target).map_err(|e| io_error(target, e))?;
    for entry in fs::read_dir(source).map_err(|e| io_error(source, e))? {
        let path = entry.map_err(|e| io_error(source, e))?.path();
        let to = target.join(path.file_name().unwrap_or_default());
        if path.is_dir() {
            copy_tree(&path, &to)?;
        } else {
            xctx_core::store::write_atomic(&to, &read(&path)?)?;
        }
    }
    Ok(())
}

fn read(path: &Path) -> Result<Vec<u8>, Error> {
    fs::read(path).map_err(|e| io_error(path, e))
}

fn io_error(path: &Path, source: std::io::Error) -> Error {
    Error::Io {
        path: path.to_owned(),
        source,
    }
}

/// Homebrew's `brew`, where it installs on Apple silicon and on Intel Macs.
const BREW_PATHS: [&str; 2] = ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"];

/// The Homebrew program, if it is installed.
pub fn brew_path() -> Option<PathBuf> {
    BREW_PATHS
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
}

/// Whether `bundled/Brewfile` lists anything that is not installed, or Homebrew itself is missing (`brew` is
/// `None`). This runs `brew bundle check`, which can take a few seconds.
pub fn tools_missing(brew: Option<&Path>, bundled: &Path) -> bool {
    let brewfile = bundled.join("Brewfile");
    if !brewfile.is_file() {
        return false;
    }
    let Some(brew) = brew else {
        return true;
    };
    !std::process::Command::new(brew)
        .args(["bundle", "check", "--file"])
        .arg(&brewfile)
        .env("HOMEBREW_NO_AUTO_UPDATE", "1")
        .env("HOMEBREW_NO_ANALYTICS", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn read_config(path: &Path) -> Result<Config, Error> {
    let text = fs::read_to_string(path).map_err(|source| Error::Io {
        path: path.to_owned(),
        source,
    })?;
    serde_saphyr::from_str(&text).map_err(|e| Error::Config {
        path: path.to_owned(),
        message: e.to_string(),
    })
}

/// zsh reads `/etc/zprofile` (the system PATH) before this; Homebrew's PATH and `~/.local/bin` (where tools
/// installed by pipx, uv and the like put their commands) are normally added by the user's own `~/.zprofile`,
/// which is not read, so they are added here, followed by the app's own `bin` directory. They go last, so
/// none shadows a system command, and a copy the user installed themselves wins over the bundled one.
fn zprofile(bundled: Option<&Path>) -> String {
    let mut out = String::from(
        r#"# Written by xctx on every start. Change plugins.yml instead.
for brew in /opt/homebrew/bin/brew /usr/local/bin/brew; do
  if [ -x "$brew" ]; then eval "$("$brew" shellenv)"; break; fi
done
[ -d "$HOME/.local/bin" ] && PATH="$PATH:$HOME/.local/bin"
"#,
    );
    if let Some(bin) = bundled
        .map(|dir| dir.join("bin"))
        .filter(|bin| bin.is_dir())
    {
        let _ = writeln!(out, "PATH=\"$PATH:\"'{}'", shell_quote(&bin));
    }
    out
}

/// `path` escaped for the inside of a single-quoted zsh string.
fn shell_quote(path: &Path) -> String {
    path.to_string_lossy().replace('\'', r"'\''")
}

fn zshrc(config: &Config, bundled: Option<&Path>) -> Result<String, Error> {
    let mut out = String::from(
        "# Written by xctx on every start. Change plugins.yml instead.\n\
         HISTFILE=\"${ZDOTDIR}/history\"\nHISTSIZE=10000\nSAVEHIST=10000\nsetopt SHARE_HISTORY\n",
    );
    for plugin in config.plugins.iter().filter(|p| p.enabled) {
        let valid = !plugin.name.is_empty()
            && !plugin.name.starts_with('.')
            && plugin
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !valid {
            return Err(Error::PluginName(plugin.name.clone()));
        }
        if let Some(dir) = bundled {
            let file = dir
                .join("plugins")
                .join(&plugin.name)
                .join(format!("{}.plugin.zsh", plugin.name));
            let quoted = shell_quote(&file);
            let _ = writeln!(out, "[ -r '{quoted}' ] && source '{quoted}'");
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn zshrc_of(data: &Path, bundled: Option<&Path>) -> String {
        let zdotdir = prepare(data, bundled).unwrap();
        fs::read_to_string(zdotdir.join(".zshrc")).unwrap()
    }

    #[test]
    fn no_config_means_no_plugins_but_still_a_working_setup() {
        let data = tempfile::tempdir().unwrap();
        let zshrc = zshrc_of(data.path(), None);
        assert!(zshrc.contains("HISTFILE"));
        assert!(!zshrc.contains("source"));
        let zdotdir = data.path().join("zdotdir");
        assert!(
            fs::read_to_string(zdotdir.join(".zprofile"))
                .unwrap()
                .contains("brew")
        );
    }

    #[test]
    fn plugins_load_in_order_and_disabled_ones_do_not() {
        let data = tempfile::tempdir().unwrap();
        let bundled = tempfile::tempdir().unwrap();
        write(
            &bundled.path().join("plugins.yml"),
            "plugins:\n  - name: b\n  - name: a\n    enabled: false\n  - name: c\n    enabled: true\n",
        );
        let zshrc = zshrc_of(data.path(), Some(bundled.path()));
        let b = zshrc.find("b.plugin.zsh").unwrap();
        let c = zshrc.find("c.plugin.zsh").unwrap();
        assert!(b < c);
        assert!(!zshrc.contains("a.plugin.zsh"));
    }

    #[test]
    fn the_users_file_replaces_the_bundled_one() {
        let data = tempfile::tempdir().unwrap();
        let bundled = tempfile::tempdir().unwrap();
        write(
            &bundled.path().join("plugins.yml"),
            "plugins:\n  - name: one\n",
        );
        write(
            &data.path().join("plugins.yml"),
            "plugins:\n  - name: two\n",
        );
        let zshrc = zshrc_of(data.path(), Some(bundled.path()));
        assert!(zshrc.contains("two.plugin.zsh"));
        assert!(!zshrc.contains("one.plugin.zsh"));
    }

    #[test]
    fn bad_files_are_errors_the_app_can_show() {
        let data = tempfile::tempdir().unwrap();
        let config = data.path().join("plugins.yml");
        for text in [
            "plugins: [",
            "plugin: []",
            "plugins:\n  - name: x\n    colour: red\n",
        ] {
            write(&config, text);
            assert!(matches!(
                prepare(data.path(), None),
                Err(Error::Config { .. })
            ));
        }
        for name in ["../x", "a b", "", ".hidden", "x'; rm -rf ~; '"] {
            write(&config, &format!("plugins:\n  - name: \"{name}\"\n"));
            let bundled = tempfile::tempdir().unwrap();
            assert!(
                matches!(
                    prepare(data.path(), Some(bundled.path())),
                    Err(Error::PluginName(_))
                ),
                "{name:?}"
            );
        }
    }

    #[test]
    fn a_real_zsh_loads_the_plugins_and_not_the_users_zshrc() {
        if !Path::new("/bin/zsh").exists() {
            return;
        }
        let data = tempfile::tempdir().unwrap();
        let bundled = tempfile::tempdir().unwrap();
        write(
            &bundled.path().join("plugins.yml"),
            "plugins:\n  - name: demo\n",
        );
        write(
            &bundled.path().join("plugins/demo/demo.plugin.zsh"),
            "export DEMO_LOADED=yes\n",
        );
        let home = tempfile::tempdir().unwrap();
        write(&home.path().join(".zshrc"), "export USERS_RC=yes\n");
        let zdotdir = prepare(data.path(), Some(bundled.path())).unwrap();
        let out = std::process::Command::new("/bin/zsh")
            .args(["-l", "-i", "-c", "echo $DEMO_LOADED/$USERS_RC/$HISTFILE"])
            .env("HOME", home.path())
            .env("ZDOTDIR", &zdotdir)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let history = zdotdir.join("history");
        assert!(
            text.contains(&format!("yes//{}", history.display())),
            "{text}"
        );
    }

    #[test]
    fn the_shipped_plugins_load_in_a_real_zsh() {
        if !Path::new("/bin/zsh").exists() {
            return;
        }
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shell");
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let zdotdir = prepare(data.path(), Some(&shipped)).unwrap();
        let out = std::process::Command::new("/bin/zsh")
            .args([
                "-l",
                "-i",
                "-c",
                "print -r -- suggest=${+functions[_zsh_autosuggest_start]} highlight=$ZSH_HIGHLIGHT_VERSION \
                 colour=$CLICOLOR strategy=${ZSH_AUTOSUGGEST_STRATEGY[*]}",
            ])
            .env("HOME", home.path())
            .env("ZDOTDIR", &zdotdir)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("suggest=1 highlight=0.8.0 colour=1 strategy=history completion"),
            "{text}"
        );
    }

    #[test]
    fn tool_setup_uses_what_is_installed_and_keeps_zoxide_out_of_home() {
        if !Path::new("/bin/zsh").exists() {
            return;
        }
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shell");
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        // Stand-ins that print what the real tools print for their zsh setup.
        for (name, body) in [
            ("fzf", "echo FZF_LOADED=yes"),
            ("zoxide", "echo ZOXIDE_LOADED=yes"),
            ("bat", "true"),
            ("kubecolor", "true"),
            ("delta", "true"),
            ("lazygit", "true"),
            ("starship", "echo STARSHIP_LOADED=yes"),
            ("mise", "echo MISE_LOADED=yes"),
            (
                "harness",
                "printf '%s\\n' '#compdef harness' '_harness() { :; }' 'compdef _harness harness'",
            ),
        ] {
            let path = bin.path().join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let zdotdir = prepare(data.path(), Some(&shipped)).unwrap();
        let out = std::process::Command::new("/bin/zsh")
            .args([
                "-i",
                "-c",
                "print -r -- $FZF_LOADED $ZOXIDE_LOADED ${aliases[cat]} ${aliases[kubectl]} $_ZO_DATA_DIR ${aliases[lg]} $GIT_CONFIG_KEY_0=$GIT_CONFIG_VALUE_0 $STARSHIP_LOADED $MISE_LOADED ${_comps[harness]}",
            ])
            .env("HOME", home.path())
            .env("ZDOTDIR", &zdotdir)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.path().display()))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let zoxide = zdotdir.join("zoxide");
        assert!(
            text.contains(&format!(
                "yes yes bat --paging=never kubecolor {} lazygit core.pager=delta yes yes _harness",
                zoxide.display()
            )),
            "{text}"
        );
    }

    #[test]
    fn commands_in_local_bin_are_found() {
        if !Path::new("/bin/zsh").exists() {
            return;
        }
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let tool = home.path().join(".local/bin/some-tool");
        write(&tool, "#!/bin/sh\n");
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let zdotdir = prepare(data.path(), None).unwrap();
        let out = std::process::Command::new("/bin/zsh")
            .args(["-l", "-c", "command -v some-tool"])
            .env("HOME", home.path())
            .env("ZDOTDIR", &zdotdir)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            tool.to_string_lossy()
        );
    }

    #[test]
    fn the_bundled_bin_directory_is_on_the_path_after_the_users_own() {
        if !Path::new("/bin/zsh").exists() {
            return;
        }
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let bundled = tempfile::tempdir().unwrap();
        for dir in [bundled.path().join("bin"), home.path().join(".local/bin")] {
            let tool = dir.join("only-bundled");
            write(&tool, "#!/bin/sh\n");
            fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        }
        // The same name in both: the user's own copy is found first.
        let both = bundled.path().join("bin/in-both");
        write(&both, "#!/bin/sh\n");
        fs::set_permissions(&both, fs::Permissions::from_mode(0o755)).unwrap();
        let theirs = home.path().join(".local/bin/in-both");
        write(&theirs, "#!/bin/sh\n");
        fs::set_permissions(&theirs, fs::Permissions::from_mode(0o755)).unwrap();
        let zdotdir = prepare(data.path(), Some(bundled.path())).unwrap();
        let found = |name: &str| {
            let out = std::process::Command::new("/bin/zsh")
                .args(["-l", "-c", &format!("command -v {name}")])
                .env("HOME", home.path())
                .env("ZDOTDIR", &zdotdir)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        assert_eq!(found("in-both"), theirs.to_string_lossy());
        assert!(found("only-bundled").starts_with(&*home.path().to_string_lossy()));
    }

    fn bundle_with_skill(text: &str) -> tempfile::TempDir {
        let bundled = tempfile::tempdir().unwrap();
        write(&bundled.path().join("skills/demo/SKILL.md"), text);
        write(&bundled.path().join("skills/demo/agents/x.yaml"), "x: 1\n");
        bundled
    }

    #[test]
    fn skills_go_to_agents_that_exist_and_nowhere_else() {
        let bundled = bundle_with_skill("v1");
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join(".claude")).unwrap();
        fs::create_dir(home.path().join(".codex")).unwrap();
        install_skills(bundled.path(), home.path()).unwrap();
        for agent in [".claude", ".codex"] {
            let skill = home.path().join(agent).join("skills/demo");
            assert_eq!(fs::read_to_string(skill.join("SKILL.md")).unwrap(), "v1");
            assert!(skill.join("agents/x.yaml").is_file());
        }
        assert!(!home.path().join(".cursor").exists());
        assert!(!home.path().join(".copilot").exists());
    }

    #[test]
    fn an_untouched_install_is_updated_but_an_edited_or_foreign_one_is_not() {
        let home = tempfile::tempdir().unwrap();
        for agent in [".claude", ".cursor", ".codex"] {
            fs::create_dir(home.path().join(agent)).unwrap();
        }
        // Not ours: installed by the user before, no mark.
        write(&home.path().join(".codex/skills/demo/SKILL.md"), "theirs");
        install_skills(bundle_with_skill("v1").path(), home.path()).unwrap();
        // Edited after xctx installed it.
        write(&home.path().join(".cursor/skills/demo/SKILL.md"), "edited");

        install_skills(bundle_with_skill("v2").path(), home.path()).unwrap();
        let read = |agent: &str| {
            fs::read_to_string(home.path().join(agent).join("skills/demo/SKILL.md")).unwrap()
        };
        assert_eq!(read(".claude"), "v2");
        assert_eq!(read(".cursor"), "edited");
        assert_eq!(read(".codex"), "theirs");
    }

    #[test]
    fn no_skills_folder_in_the_bundle_is_fine() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join(".claude")).unwrap();
        let bundled = tempfile::tempdir().unwrap();
        install_skills(bundled.path(), home.path()).unwrap();
        assert!(!home.path().join(".claude/skills").exists());
    }

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        write(&path, &format!("#!/bin/sh\n{body}\n"));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn tools_are_missing_without_homebrew_or_when_the_check_fails() {
        let bundled = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let ok = script(bin.path(), "brew-ok", "exit 0");
        let failing = script(bin.path(), "brew-missing-tools", "exit 1");
        // No Brewfile, nothing to install.
        assert!(!tools_missing(None, bundled.path()));
        write(&bundled.path().join("Brewfile"), "brew \"jq\"\n");
        assert!(tools_missing(None, bundled.path()));
        assert!(!tools_missing(Some(&ok), bundled.path()));
        assert!(tools_missing(Some(&failing), bundled.path()));
    }

    #[test]
    fn the_setup_script_runs_brew_bundle_on_the_bundled_brewfile() {
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shell");
        let setup = shipped.join("bin/xctx-setup");
        let status = std::process::Command::new("/bin/sh")
            .arg("-n")
            .arg(&setup)
            .status()
            .unwrap();
        assert!(status.success());

        let bin = tempfile::tempdir().unwrap();
        let log = bin.path().join("log");
        script(
            bin.path(),
            "brew",
            &format!("echo \"$@\" >> '{}'", log.display()),
        );
        let out = std::process::Command::new("/bin/sh")
            .arg(&setup)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.path().display()))
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let called = fs::read_to_string(&log).unwrap();
        assert!(called.contains("bundle --file="), "{called}");
        assert!(called.trim().ends_with("Brewfile"), "{called}");
    }

    #[test]
    fn the_bundled_tools_manifest_is_well_formed() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shell/tools.txt");
        let manifest = fs::read_to_string(path).unwrap();
        let rows: Vec<Vec<&str>> = manifest
            .lines()
            .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
            .map(|line| line.split_whitespace().collect())
            .collect();
        assert!(!rows.is_empty());
        let mut names = std::collections::HashSet::new();
        for row in rows {
            // name, archive URL, SHA-256, program path, and optionally a licence URL.
            assert!((4..=5).contains(&row.len()), "{row:?}");
            assert!(names.insert(row[0]), "{} is listed twice", row[0]);
            assert!(row[1].starts_with("https://"), "{row:?}");
            assert!(
                row[2].len() == 64 && row[2].chars().all(|c| c.is_ascii_hexdigit()),
                "{row:?}"
            );
            if let Some(licence) = row.get(4) {
                assert!(licence.starts_with("https://"), "{row:?}");
            }
        }
    }
}
