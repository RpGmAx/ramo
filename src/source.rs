use std::path::{Path, PathBuf};

use crate::text::{Language, tr};
use crate::workspace::Repo;

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Config {
    sources: Vec<PathBuf>,
    /// The single source of configs written before several were possible.
    #[serde(skip_serializing)]
    source: Option<PathBuf>,
    /// None follows the PC.
    #[serde(skip_serializing_if = "Option::is_none")]
    language: Option<Language>,
    /// Width and height.
    #[serde(skip_serializing_if = "Option::is_none")]
    window: Option<[f32; 2]>,
}

impl Config {
    fn load(config: &Path) -> Self {
        let mut config: Self = std::fs::read_to_string(config)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        if config.sources.is_empty() {
            config.sources.extend(config.source.take());
        }
        config
    }

    fn save(&self, config: &Path) -> anyhow::Result<()> {
        if let Some(dir) = config.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(config, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}

pub fn config_file() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_default()
        .join("ramo/config.json")
}

pub fn load_saved(config: &Path) -> Vec<PathBuf> {
    Config::load(config).sources
}

pub fn save(config: &Path, sources: &[PathBuf]) -> anyhow::Result<()> {
    let saved = Config {
        sources: sources.to_vec(),
        ..Config::load(config)
    };
    saved.save(config)
}

pub fn saved_language(config: &Path) -> Option<Language> {
    Config::load(config).language
}

pub fn save_language(config: &Path, language: Language) -> anyhow::Result<()> {
    let saved = Config {
        language: Some(language),
        ..Config::load(config)
    };
    saved.save(config)
}

pub fn saved_window_size(config: &Path) -> Option<[f32; 2]> {
    Config::load(config).window
}

pub fn save_window_size(config: &Path, size: [f32; 2]) -> anyhow::Result<()> {
    let saved = Config {
        window: Some(size),
        ..Config::load(config)
    };
    saved.save(config)
}

#[derive(Debug)]
pub struct Loaded {
    pub path: PathBuf,
    pub title: String,
    pub repos: Result<Vec<Repo>, String>,
}

/// A repo already listed by an earlier source is left out of the later ones.
pub fn load_all(paths: &[PathBuf]) -> Vec<Loaded> {
    let mut seen = std::collections::HashSet::new();
    paths
        .iter()
        .map(|path| Loaded {
            path: path.clone(),
            title: title(path),
            repos: load_repos(path)
                .map(|repos| {
                    repos
                        .into_iter()
                        .filter(|repo| {
                            seen.insert(repo.path.canonicalize().unwrap_or(repo.path.clone()))
                        })
                        .collect()
                })
                .map_err(|e| e.to_string()),
        })
        .collect()
}

/// Refuses a path that would add no repo: not a repo, a source already followed, or repos
/// already shown through another source.
pub fn check_addition(path: &Path, sources: &[PathBuf], shown: &[PathBuf]) -> anyhow::Result<()> {
    let canonical = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_owned());
    let repos = load_repos(path)?;
    let target = canonical(path);
    if sources.iter().any(|s| canonical(s) == target)
        || (path.is_dir()
            && sources
                .iter()
                .filter(|s| s.is_dir())
                .any(|s| load_repos(s).is_ok_and(|r| r == repos)))
    {
        anyhow::bail!(tr(
            "This source is already followed.",
            "Cette source est déjà suivie."
        ));
    }
    let shown: std::collections::HashSet<PathBuf> = shown.iter().map(|p| canonical(p)).collect();
    if repos.iter().all(|r| shown.contains(&canonical(&r.path))) {
        anyhow::bail!(tr(
            "These repos are already shown.",
            "Ces dépôts sont déjà affichés."
        ));
    }
    Ok(())
}

/// A workspace file is named by its stem, a folder by its name.
pub fn title(path: &Path) -> String {
    let name = if path.extension().is_some_and(|e| e == "code-workspace") {
        path.file_stem()
    } else {
        path.file_name()
    };
    name.map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// A file is read as a VS Code workspace; a folder resolves to the git repo containing it.
pub fn load_repos(source: &Path) -> anyhow::Result<Vec<Repo>> {
    if !source.exists() {
        anyhow::bail!(tr(
            "This file or folder no longer exists.",
            "Ce fichier ou ce dossier n'existe plus."
        ));
    }
    if source.is_file() {
        return crate::workspace::load_workspace(source);
    }
    let root = crate::git::toplevel(source).map_err(|_| {
        anyhow::anyhow!(tr(
            "This folder is not a git repo.",
            "Ce dossier n'est pas un dépôt git."
        ))
    })?;
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.display().to_string());
    Ok(vec![Repo { name, path: root }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git_init(dir: &Path) {
        let ok = Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }

    #[test]
    fn saved_sources_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("sub/config.json");

        save(&config, &["/a".into(), "/b".into()]).unwrap();

        assert_eq!(
            load_saved(&config),
            [PathBuf::from("/a"), PathBuf::from("/b")]
        );
    }

    #[test]
    fn language_and_sources_are_saved_apart() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        std::fs::write(&config, r#"{"source": "/a"}"#).unwrap();
        assert_eq!(saved_language(&config), None);

        save_language(&config, Language::French).unwrap();
        assert_eq!(load_saved(&config), [PathBuf::from("/a")]);

        save(&config, &["/b".into()]).unwrap();
        assert_eq!(saved_language(&config), Some(Language::French));
        assert_eq!(load_saved(&config), [PathBuf::from("/b")]);
    }

    #[test]
    fn window_size_is_saved_apart_from_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        save(&config, &["/a".into()]).unwrap();
        assert_eq!(saved_window_size(&config), None);

        save_window_size(&config, [900.0, 640.0]).unwrap();
        save(&config, &["/b".into()]).unwrap();

        assert_eq!(saved_window_size(&config), Some([900.0, 640.0]));
        assert_eq!(load_saved(&config), [PathBuf::from("/b")]);
    }

    #[test]
    fn legacy_single_source_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        std::fs::write(&config, r#"{"source": "/home/me/repo"}"#).unwrap();

        assert_eq!(load_saved(&config), [PathBuf::from("/home/me/repo")]);
    }

    #[test]
    fn no_saved_source_when_config_is_missing() {
        let dir = tempfile::tempdir().unwrap();

        assert!(load_saved(&dir.path().join("config.json")).is_empty());
    }

    #[test]
    fn repo_in_two_sources_is_listed_once() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("r");
        std::fs::create_dir(&repo).unwrap();
        git_init(&repo);
        let ws = dir.path().join("w.code-workspace");
        std::fs::write(&ws, r#"{"folders": [{"path": "r"}]}"#).unwrap();

        let loaded = load_all(&[ws, repo]);

        assert_eq!(loaded[0].repos.as_ref().unwrap().len(), 1);
        assert_eq!(loaded[1].repos, Ok(vec![]));
    }

    #[test]
    fn broken_source_keeps_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("r");
        std::fs::create_dir(&repo).unwrap();
        git_init(&repo);

        let loaded = load_all(&[dir.path().join("gone.code-workspace"), repo]);

        assert!(loaded[0].repos.is_err());
        assert_eq!(loaded[1].repos.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn missing_source_says_so() {
        let dir = tempfile::tempdir().unwrap();

        let err = load_repos(&dir.path().join("gone.code-workspace"))
            .unwrap_err()
            .to_string();

        assert_eq!(err, "This file or folder no longer exists.");
    }

    fn repo_in(dir: &Path, name: &str) -> PathBuf {
        let repo = dir.join(name);
        std::fs::create_dir_all(&repo).unwrap();
        git_init(&repo);
        repo
    }

    #[test]
    fn adding_a_folder_that_is_no_repo_is_refused() {
        let dir = tempfile::tempdir().unwrap();

        let err = check_addition(dir.path(), &[], &[])
            .unwrap_err()
            .to_string();

        assert_eq!(err, "This folder is not a git repo.");
    }

    #[test]
    fn adding_a_followed_source_again_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let repo = repo_in(dir.path(), "r");
        let through_subfolder = repo.join("sub/..");
        std::fs::create_dir(repo.join("sub")).unwrap();

        let err = check_addition(
            &through_subfolder,
            std::slice::from_ref(&repo),
            std::slice::from_ref(&repo),
        )
        .unwrap_err()
        .to_string();

        assert_eq!(err, "This source is already followed.");
    }

    #[test]
    fn adding_repos_already_shown_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let repo = repo_in(dir.path(), "r");
        let ws = dir.path().join("w.code-workspace");
        std::fs::write(&ws, r#"{"folders": [{"path": "r"}]}"#).unwrap();

        // Shown through the workspace, whose paths are not canonical.
        let err = check_addition(&repo, &[ws], &[dir.path().join("r")])
            .unwrap_err()
            .to_string();

        assert_eq!(err, "These repos are already shown.");
    }

    #[test]
    fn adding_a_new_repo_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let shown = repo_in(dir.path(), "a");
        let new = repo_in(dir.path(), "b");

        assert!(
            check_addition(
                &new,
                std::slice::from_ref(&shown),
                std::slice::from_ref(&shown)
            )
            .is_ok()
        );
    }

    #[test]
    fn titles() {
        assert_eq!(title(Path::new("/x/equipe.code-workspace")), "equipe");
        assert_eq!(title(Path::new("/x/reposync")), "reposync");
    }

    #[test]
    fn git_folder_is_a_single_repo() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("myrepo");
        std::fs::create_dir(&repo).unwrap();
        git_init(&repo);

        assert_eq!(
            load_repos(&repo).unwrap(),
            vec![Repo {
                name: "myrepo".into(),
                path: repo.canonicalize().unwrap(),
            }]
        );
    }

    #[test]
    fn subfolder_of_a_repo_resolves_to_its_root() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("myrepo");
        std::fs::create_dir_all(repo.join("src/deep")).unwrap();
        git_init(&repo);

        let repos = load_repos(&repo.join("src/deep")).unwrap();

        assert_eq!(repos[0].path, repo.canonicalize().unwrap());
    }

    #[test]
    fn non_git_folder_errors() {
        let dir = tempfile::tempdir().unwrap();

        let err = load_repos(dir.path()).unwrap_err().to_string();

        assert_eq!(err, "This folder is not a git repo.");
    }

    #[test]
    fn workspace_file_lists_its_folders() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("w.code-workspace");
        std::fs::write(&file, r#"{"folders": [{"path": "a"}, {"path": "b"}]}"#).unwrap();

        let names: Vec<_> = load_repos(&file)
            .unwrap()
            .into_iter()
            .map(|r| r.name)
            .collect();

        assert_eq!(names, ["a", "b"]);
    }
}
