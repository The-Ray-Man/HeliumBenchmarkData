//! What CI benchmarked each Helium commit for (`bench_targets`): a main
//! commit, or a head of a PR. Nothing here deletes anything: CI-owned runs
//! are kept for every commit, also after their PR is closed.
//!
//! `bench --ci` registers the commit it measures (`ci::start`): a main commit,
//! or a head of a PR (which reopens the PR if it was closed). [`close_pr`]
//! marks all heads of a PR closed. [`sync`] adds the targets of every main
//! commit (from the start commit on) and of the current head of every open
//! PR, and marks the PRs not given closed.

use std::collections::HashSet;
use std::path::Path;

use log::info;
use sea_orm::ActiveValue::Set;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait, IntoActiveModel,
    QueryFilter, QuerySelect, TransactionTrait,
};

use crate::db::sea_orm_active_enums::BenchRunStatus;
use crate::db::{bench_runs, bench_targets};
use crate::utils::{git, git_output};

/// Helium's `main` branch on `origin`.
const MAIN: &str = "main";

/// The main commits from `start` on, oldest first, as `origin` has them
/// now: fetches `main` into `origin/main` in the checkout at `dir` (its
/// working tree is not touched), then follows first parents back to `start`.
/// Fails if `start` is not on main.
pub fn main_commits(dir: &Path, start: &str) -> std::io::Result<Vec<String>> {
    let remote = format!("origin/{MAIN}");
    git(dir, &["fetch", "--quiet", "origin", &format!("+refs/heads/{MAIN}:refs/remotes/{remote}")])?;
    if !git_output(dir, &["merge-base", "--is-ancestor", start, &remote])?.status.success() {
        return Err(std::io::Error::other(format!("start commit {start} is not on {remote}")));
    }
    let after = git(dir, &["rev-list", "--reverse", "--first-parent", &format!("{start}..{remote}"), "--"])?;
    let commits: Vec<String> = std::iter::once(start.to_string())
        .chain(after.lines().map(str::to_string))
        .collect();
    info!("{remote}: {} commits from {start} on", commits.len());
    Ok(commits)
}

/// The commits CI should have runs for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Desired {
    /// Main commits from the start commit on, oldest first.
    pub main: Vec<String>,
    /// `(PR number, head commit)` of every open PR.
    pub prs: Vec<(i32, String)>,
}

impl Desired {
    /// One target per main commit and per PR: `(commit, pr_number, main_position)`.
    fn targets(&self) -> Vec<(&str, Option<i32>, Option<i32>)> {
        let main = self.main.iter().enumerate().map(|(i, c)| (c.as_str(), None, Some(i as i32)));
        let prs = self.prs.iter().map(|(n, c)| (c.as_str(), Some(*n), None));
        main.chain(prs).collect()
    }
}

/// Adds a target for every commit of `desired` that has none, corrects the
/// `main_position` of main commits, reopens the PRs of `desired` and marks
/// every other PR closed ([`set_closed`]). Never deletes a target or a run.
/// Returns the targeted commits of `desired` without a `COMPLETE` run: main
/// commits first, oldest first, then PR heads.
pub async fn sync(con: &DatabaseConnection, desired: &Desired) -> Result<Vec<String>, DbErr> {
    let txn = con.begin().await?;
    let now = chrono::Local::now().fixed_offset();
    let wanted = desired.targets();
    let existing = bench_targets::Entity::find().all(&txn).await?;

    let (mut added, mut moved) = (0, 0);
    for &(commit, pr_number, main_position) in &wanted {
        match existing.iter().find(|t| t.helium_commit == commit && t.pr_number == pr_number) {
            Some(t) if t.main_position == main_position => {}
            Some(t) => {
                let mut row = t.clone().into_active_model();
                row.main_position = Set(main_position);
                row.updated_at = Set(now);
                row.update(&txn).await?;
                moved += 1;
            }
            None => {
                bench_targets::ActiveModel {
                    helium_commit: Set(commit.to_string()),
                    pr_number: Set(pr_number),
                    main_position: Set(main_position),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(&txn)
                .await?;
                added += 1;
            }
        }
    }
    let open: Vec<i32> = desired.prs.iter().map(|(n, _)| *n).collect();
    let mut reopened = 0;
    for &pr in &open {
        reopened += set_closed(&txn, pr, false).await?;
    }
    let mut closed_prs: Vec<i32> = existing
        .iter()
        .filter_map(|t| t.pr_number)
        .filter(|pr| !open.contains(pr))
        .collect();
    closed_prs.sort_unstable();
    closed_prs.dedup();
    let mut closed = 0;
    for &pr in &closed_prs {
        closed += set_closed(&txn, pr, true).await?;
    }
    info!(
        "targets: {} main commits, {} open PRs ({added} added, {moved} moved, {reopened} reopened, {closed} closed)",
        desired.main.len(),
        desired.prs.len()
    );
    txn.commit().await?;

    let complete: HashSet<String> = bench_runs::Entity::find()
        .select_only()
        .column(bench_runs::Column::HeliumCommit)
        .filter(bench_runs::Column::Status.eq(BenchRunStatus::Complete))
        .into_tuple()
        .all(con)
        .await?
        .into_iter()
        .collect();
    let mut missing = Vec::new();
    for (commit, _, _) in wanted {
        if !complete.contains(commit) && !missing.iter().any(|m| m == commit) {
            missing.push(commit.to_string());
        }
    }
    info!("{} targeted commits have no complete run", missing.len());
    Ok(missing)
}

/// Marks all heads of PR `pr_number` closed. Its targets and runs are kept.
pub async fn close_pr(con: &DatabaseConnection, pr_number: i32) -> Result<(), DbErr> {
    let changed = set_closed(con, pr_number, true).await?;
    info!("PR #{pr_number}: {changed} target(s) marked closed");
    Ok(())
}

/// Sets `closed_at` of PR `pr_number`'s targets to now (`closed`) or back to
/// NULL (reopened). Targets already in that state keep their row as it is
/// (so a closed PR keeps the time it was first closed). `updated_at` is left
/// alone: the dashboards take a PR's newest benchmarked head from it.
/// Returns the number of targets changed.
pub async fn set_closed<C: ConnectionTrait>(con: &C, pr_number: i32, closed: bool) -> Result<u64, DbErr> {
    let now = chrono::Local::now().fixed_offset();
    let closed_at: Option<chrono::DateTime<chrono::FixedOffset>> = closed.then_some(now);
    let state = if closed {
        bench_targets::Column::ClosedAt.is_null()
    } else {
        bench_targets::Column::ClosedAt.is_not_null()
    };
    Ok(bench_targets::Entity::update_many()
        .col_expr(bench_targets::Column::ClosedAt, Expr::value(closed_at))
        .filter(bench_targets::Column::PrNumber.eq(pr_number))
        .filter(state)
        .exec(con)
        .await?
        .rows_affected)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A commit in `dir` with no changes; returns its hash.
    fn commit(dir: &Path, message: &str) -> String {
        git(dir, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "--quiet", "--allow-empty", "-m", message]).unwrap();
        git(dir, &["rev-parse", "HEAD"]).unwrap()
    }

    #[test]
    fn lists_main_commits_from_origin() {
        let root = std::env::temp_dir().join(format!("main_commits_test_{}", std::process::id()));
        let (upstream, clone) = (root.join("upstream"), root.join("clone"));
        std::fs::create_dir_all(&upstream).unwrap();
        git(&upstream, &["init", "--quiet", "--initial-branch", MAIN]).unwrap();
        let c: Vec<String> = (1..=3).map(|i| commit(&upstream, &format!("c{i}"))).collect();
        git(&root, &["clone", "--quiet", "upstream", "clone"]).unwrap();

        assert_eq!(main_commits(&clone, &c[1]).unwrap(), [c[1].clone(), c[2].clone()]);
        assert_eq!(main_commits(&clone, &c[2]).unwrap(), [c[2].clone()]);

        // New commits on origin are fetched; the clone's checkout stays put.
        let c4 = commit(&upstream, "c4");
        assert_eq!(main_commits(&clone, &c[1]).unwrap(), [c[1].clone(), c[2].clone(), c4]);
        assert_eq!(git(&clone, &["rev-parse", "HEAD"]).unwrap(), c[2]);

        // A commit that is not on main.
        git(&upstream, &["checkout", "--quiet", "-b", "side", &c[0]]).unwrap();
        let side = commit(&upstream, "side");
        git(&clone, &["fetch", "--quiet", "origin", "side"]).unwrap();
        assert!(main_commits(&clone, &side).is_err());

        std::fs::remove_dir_all(&root).unwrap();
    }
}
