use std::time::Duration;

use crate::git::{ChangeKind, RepoStatus};
use crate::text::{Language, tr};
use crate::trf;

pub fn branch_label(status: &RepoStatus) -> String {
    status
        .branch
        .clone()
        .unwrap_or_else(|| tr("(detached HEAD)", "(HEAD détachée)").into())
}

pub fn matches_filter(branch: &str, filter: &str) -> bool {
    branch.to_lowercase().contains(&filter.to_lowercase())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Clean,
    Behind,
    Ahead,
    Unpublished,
    Detached,
    Error,
}

pub fn tone(status: &Result<RepoStatus, String>) -> Tone {
    let Ok(status) = status else {
        return Tone::Error;
    };
    match (&status.branch, &status.upstream) {
        (None, _) => Tone::Detached,
        (Some(_), None) => Tone::Unpublished,
        _ if status.behind > 0 => Tone::Behind,
        _ if status.ahead > 0 => Tone::Ahead,
        _ => Tone::Clean,
    }
}

pub fn sync_label(status: &RepoStatus) -> String {
    if status.branch.is_some() && status.upstream.is_none() {
        return tr("Publish", "Publier").into();
    }
    match (status.behind, status.ahead) {
        (0, 0) => tr("Up to date", "À jour").into(),
        (behind, 0) => format!("Sync ↓{behind}"),
        (0, ahead) => format!("Sync ↑{ahead}"),
        (behind, ahead) => format!("Sync ↓{behind} ↑{ahead}"),
    }
}

/// Whether syncing every repo at once includes this one. An unpublished branch is left out:
/// it may not be meant for the remote yet.
pub fn to_sync(status: &RepoStatus) -> bool {
    status.branch.is_some() && status.upstream.is_some() && (status.behind > 0 || status.ahead > 0)
}

fn count(n: u32, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

pub fn details(status: &RepoStatus) -> Vec<String> {
    let mut parts = Vec::new();
    if status.branch.is_some() && status.upstream.is_none() {
        parts.push(tr("unpublished branch", "branche non publiée").into());
    }
    if status.behind > 0 {
        parts.push(count(
            status.behind,
            tr("commit to pull", "commit à récupérer"),
            tr("commits to pull", "commits à récupérer"),
        ));
    }
    if status.ahead > 0 {
        parts.push(count(
            status.ahead,
            tr("commit to push", "commit à envoyer"),
            tr("commits to push", "commits à envoyer"),
        ));
    }
    parts
}

pub fn files_label(n: u32) -> String {
    count(
        n,
        tr("changed file", "fichier modifié"),
        tr("changed files", "fichiers modifiés"),
    )
}

pub fn worktrees_label(n: u32) -> String {
    count(n, "worktree", "worktrees")
}

pub fn change_label(kind: ChangeKind) -> (&'static str, &'static str) {
    match kind {
        ChangeKind::Modified => ("M", tr("modified", "modifié")),
        ChangeKind::Added => ("A", tr("added", "ajouté")),
        ChangeKind::Deleted => ("D", tr("deleted", "supprimé")),
        ChangeKind::Renamed => ("R", tr("renamed", "renommé")),
        ChangeKind::Untracked => ("N", tr("new, untracked", "nouveau, non suivi")),
        ChangeKind::Conflicted => ("!", tr("in conflict", "en conflit")),
    }
}

fn ago(elapsed: Duration) -> String {
    let minutes = elapsed.as_secs() / 60;
    match minutes {
        0 => tr("just now", "à l'instant").to_owned(),
        1..60 => trf!("{minutes} min ago", "il y a {minutes} min"),
        60..1440 => trf!("{} h ago", "il y a {} h", minutes / 60),
        _ => trf!("{} d ago", "il y a {} j", minutes / 1440),
    }
}

pub fn fetched_ago(elapsed: Duration) -> String {
    trf!("fetched {}", "fetch {}", ago(elapsed))
}

pub fn touched_ago(elapsed: Duration) -> String {
    ago(elapsed)
}

/// "340 MB", "1.2 GB", or in French "1,2 Go": one decimal from the gigabyte on.
pub fn size_label(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= KB * KB * KB {
        let value = format!("{:.1}", b / (KB * KB * KB));
        return match Language::current() {
            Language::English => format!("{value} GB"),
            Language::French => format!("{} Go", value.replace('.', ",")),
        };
    }
    let (value, unit) = if b >= KB * KB {
        (b / (KB * KB), tr("MB", "Mo"))
    } else {
        (b / KB, tr("KB", "Ko"))
    };
    format!("{} {unit}", value.round() as u64)
}

/// A worktree untouched for two weeks is probably done with or forgotten.
pub fn is_stale(elapsed: Duration) -> bool {
    elapsed > Duration::from_secs(14 * 86_400)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracked(ahead: u32, behind: u32) -> RepoStatus {
        RepoStatus {
            branch: Some("main".into()),
            upstream: Some("origin/main".into()),
            ahead,
            behind,
            ..Default::default()
        }
    }

    #[test]
    fn sizes() {
        assert_eq!(size_label(0), "0 KB");
        assert_eq!(size_label(12 * 1024), "12 KB");
        assert_eq!(size_label(340 * 1024 * 1024), "340 MB");
        assert_eq!(size_label(1_288_490_189), "1.2 GB");
    }

    #[test]
    fn detached_head_label() {
        let status = RepoStatus {
            branch: None,
            upstream: None,
            ..tracked(0, 0)
        };
        assert_eq!(branch_label(&status), "(detached HEAD)");
    }

    #[test]
    fn filter_is_case_insensitive_substring() {
        assert!(matches_filter("TICKET-1234-devices", "ticket-12"));
        assert!(matches_filter("main", ""));
        assert!(!matches_filter("main", "feat"));
    }

    #[test]
    fn tone_by_state() {
        assert_eq!(tone(&Ok(tracked(0, 0))), Tone::Clean);
        assert_eq!(tone(&Ok(tracked(0, 2))), Tone::Behind);
        // Sync pulls first, so a diverged branch reads as behind.
        assert_eq!(tone(&Ok(tracked(1, 2))), Tone::Behind);
        assert_eq!(tone(&Ok(tracked(1, 0))), Tone::Ahead);
        let unpublished = RepoStatus {
            upstream: None,
            ..tracked(0, 0)
        };
        assert_eq!(tone(&Ok(unpublished)), Tone::Unpublished);
        let detached = RepoStatus {
            branch: None,
            upstream: None,
            ..tracked(0, 0)
        };
        assert_eq!(tone(&Ok(detached)), Tone::Detached);
        assert_eq!(tone(&Err("x".into())), Tone::Error);
    }

    #[test]
    fn sync_label_carries_the_counts() {
        assert_eq!(sync_label(&tracked(0, 0)), "Up to date");
        assert_eq!(sync_label(&tracked(0, 2)), "Sync ↓2");
        assert_eq!(sync_label(&tracked(1, 0)), "Sync ↑1");
        assert_eq!(sync_label(&tracked(1, 2)), "Sync ↓2 ↑1");
        let unpublished = RepoStatus {
            upstream: None,
            ..tracked(0, 0)
        };
        assert_eq!(sync_label(&unpublished), "Publish");
    }

    #[test]
    fn only_published_branches_with_commits_to_move_are_to_sync() {
        assert!(to_sync(&tracked(1, 0)));
        assert!(to_sync(&tracked(0, 1)));
        assert!(!to_sync(&tracked(0, 0)));
        let unpublished = RepoStatus {
            upstream: None,
            ..tracked(0, 0)
        };
        assert!(!to_sync(&unpublished));
    }

    #[test]
    fn details_spell_out_the_state() {
        let status = RepoStatus {
            changed: 1,
            ..tracked(3, 1)
        };
        assert_eq!(
            details(&status),
            vec!["1 commit to pull", "3 commits to push"]
        );
        let dirty = RepoStatus {
            changed: 4,
            ..tracked(0, 0)
        };
        // Files and worktrees get their own toggles in the window.
        assert!(details(&dirty).is_empty());
        let unpublished = RepoStatus {
            upstream: None,
            ..tracked(0, 0)
        };
        assert_eq!(details(&unpublished), vec!["unpublished branch"]);
        let detached = RepoStatus {
            branch: None,
            upstream: None,
            ..tracked(0, 0)
        };
        // The branch line already says it.
        assert!(details(&detached).is_empty());
        assert!(details(&tracked(0, 0)).is_empty());
    }

    #[test]
    fn fetched_ago_rounds_down() {
        use std::time::Duration;
        assert_eq!(fetched_ago(Duration::from_secs(20)), "fetched just now");
        assert_eq!(fetched_ago(Duration::from_secs(150)), "fetched 2 min ago");
        assert_eq!(
            fetched_ago(Duration::from_secs(3 * 3600 + 59)),
            "fetched 3 h ago"
        );
        assert_eq!(
            fetched_ago(Duration::from_secs(50 * 3600)),
            "fetched 2 d ago"
        );
    }

    #[test]
    fn plural_counts() {
        assert_eq!(files_label(1), "1 changed file");
        assert_eq!(files_label(4), "4 changed files");
        assert_eq!(worktrees_label(1), "1 worktree");
        assert_eq!(worktrees_label(7), "7 worktrees");
    }

    #[test]
    fn change_letters_and_words() {
        use crate::git::ChangeKind;
        assert_eq!(change_label(ChangeKind::Modified), ("M", "modified"));
        assert_eq!(change_label(ChangeKind::Untracked), ("N", "new, untracked"));
        assert_eq!(change_label(ChangeKind::Conflicted), ("!", "in conflict"));
    }

    #[test]
    fn worktree_age() {
        use std::time::Duration;
        let day = 86_400;
        assert_eq!(touched_ago(Duration::from_secs(150)), "2 min ago");
        assert_eq!(touched_ago(Duration::from_secs(40 * day)), "40 d ago");
        assert!(!is_stale(Duration::from_secs(13 * day)));
        assert!(is_stale(Duration::from_secs(15 * day)));
    }

    #[test]
    fn in_french_too() {
        use std::time::Duration;
        Language::French.speak_here(|| {
            assert_eq!(size_label(1_288_490_189), "1,2 Go");
            assert_eq!(sync_label(&tracked(0, 0)), "À jour");
            assert_eq!(
                details(&tracked(3, 1)),
                vec!["1 commit à récupérer", "3 commits à envoyer"]
            );
            assert_eq!(files_label(4), "4 fichiers modifiés");
            assert_eq!(fetched_ago(Duration::from_secs(150)), "fetch il y a 2 min");
        });
    }
}
