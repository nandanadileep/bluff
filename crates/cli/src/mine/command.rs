use std::path::Path;
use std::process::ExitCode;

use anyhow::Result;

use crate::args::MineArgs;
use crate::{awake, shell};

/// Looks through a repo's history for commits that could become tasks.
pub fn run(args: &MineArgs) -> Result<ExitCode> {
    awake::keep_awake();
    shell::catch_interrupts()?;
    let (commits, mut funnel) = super::scan(&args.repo, args.scan, args.only.as_deref())?;
    let (candidates, github) = if commits.is_empty() {
        (Vec::new(), None)
    } else {
        let (owner, name) = super::issues::github_of(&args.repo)?;
        let gh = super::issues::Gh::new("gh", &owner, &name);
        // Answers are kept, so a run that stops starts again where it left off.
        let cache = Path::new("results/mine-cache").join(format!("{owner}-{name}.jsonl"));
        let gh = super::issues::Cached::new(gh, &cache)?;
        (super::issues::attach(commits, &gh)?, Some((owner, name)))
    };
    funnel.with_issue = candidates.len();
    // The commit's title says BUG, but the issue it closes can be a cleanup or docs.
    let candidates: Vec<_> = match &args.only {
        Some(kinds) => {
            let kept: Vec<_> = candidates
                .into_iter()
                .filter(|candidate| super::issues::of_kind(&candidate.issue, kinds))
                .collect();
            funnel.kind_issue = Some(kept.len());
            kept
        }
        None => candidates,
    };
    let candidates: Vec<_> = candidates
        .into_iter()
        .filter(|candidate| super::issues::usable(&candidate.issue, args.max_issue_chars))
        .collect();
    funnel.usable_issue = candidates.len();
    let candidates = super::issues::one_per_issue(candidates);
    funnel.one_per_issue = candidates.len();
    let Some(setup) = &args.setup else {
        super::print(&candidates.iter().collect::<Vec<_>>(), &funnel);
        println!("add --setup \"<install command>\" to verify them by running their tests");
        return Ok(ExitCode::SUCCESS);
    };
    println!(
        "verifying {} commits: the repo's setup command and tests run on this machine, \
         not in a sandbox",
        candidates.len()
    );
    let runner = args.pytest.as_deref().unwrap_or(super::verify::PYTEST);
    let source = super::source_of(&args.repo);
    let out = args.out.as_deref().unwrap_or(Path::new("tasks-mined"));
    // Each task is written as soon as it passes, so a crash keeps what was found.
    let mut written = 0;
    let (verified, tried) = super::verify::verify_all(
        &source,
        candidates,
        setup,
        runner,
        shell::command_limit(args.command_limit_secs),
        args.max_tasks,
        |task| {
            let Some((owner, name)) = &github else {
                return Ok(());
            };
            let url = format!("https://github.com/{owner}/{name}");
            let files =
                super::write::write_all(out, name, &url, setup, std::slice::from_ref(task))?;
            for file in &files {
                println!("  wrote {}", file.display());
            }
            written += files.len();
            Ok(())
        },
    )?;
    funnel.verified = Some(super::Verification {
        passed: verified.len(),
        tried,
    });
    let kept: Vec<&super::Candidate> = verified.iter().map(|task| &task.candidate).collect();
    super::print(&kept, &funnel);
    if verified.is_empty() {
        println!("no task passed verification, so no file was written");
    } else {
        println!("wrote {written} new task files to {}", out.display());
    }
    Ok(ExitCode::SUCCESS)
}
