//! The issue text a task's instruction comes from. A fix commit is only a
//! candidate if it is linked to a real issue: an issue is written before the fix
//! exists, so unlike a commit message it does not describe the solution.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Candidate, Commit, mentioned_numbers};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub url: String,
    /// The label names on the issue. Lines saved before labels were kept lack
    /// this field, so they fail to parse and are asked for again.
    pub labels: Vec<String>,
}

impl Issue {
    /// What the agent is told to do.
    pub fn instruction(&self) -> String {
        // GitHub keeps the Windows line breaks people type.
        format!("{}\n\n{}", self.title.trim(), self.body.trim())
            .trim()
            .replace("\r\n", "\n")
    }
}

/// What a number from a commit message turned out to be.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Found {
    Issue(Issue),
    /// A pull request, and the issues it says it closes.
    PullRequest {
        closes: Vec<Issue>,
    },
    /// Nothing with that number.
    Nothing,
}

/// Where issues come from. A trait, so tests need no network.
pub trait Source {
    /// An `Err` is a problem with the lookup itself, such as being logged out,
    /// and is never read as "no such issue".
    fn look_up(&self, number: u64) -> Result<Found>;
}

/// The issue a commit is about: the first number in its message that is an
/// issue, or a pull request that closes one.
fn issue_for(numbers: &[u64], source: &dyn Source) -> Result<Option<Issue>> {
    for &number in numbers {
        match source.look_up(number)? {
            Found::Issue(issue) => return Ok(Some(issue)),
            Found::PullRequest { closes } => {
                if let Some(issue) = closes.into_iter().next() {
                    return Ok(Some(issue));
                }
            }
            Found::Nothing => {}
        }
    }
    Ok(None)
}

/// Keeps the commits that are linked to an issue, with that issue.
pub fn attach(commits: Vec<Commit>, source: &dyn Source) -> Result<Vec<Candidate>> {
    let mut candidates = Vec::new();
    let total = commits.len();
    for (done, commit) in commits.into_iter().enumerate() {
        if crate::shell::interrupted() {
            bail!("interrupted");
        }
        if done % 25 == 0 {
            println!("  looking up issues: {done} of {total} commits");
        }
        let numbers = mentioned_numbers(&commit.message);
        if let Some(issue) = issue_for(&numbers, source)? {
            candidates.push(Candidate { commit, issue });
        }
    }
    Ok(candidates)
}

/// An issue that can be a task: not a question or a tracking issue, and short
/// enough to be an instruction.
pub fn usable(issue: &Issue, max_chars: usize) -> bool {
    let title = issue.title.to_lowercase();
    let head = title
        .split_once(':')
        .map_or(title.as_str(), |(head, _)| head);
    let words: Vec<&str> = head
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|word| !word.is_empty())
        .collect();
    let not_a_bug = words
        .iter()
        .any(|word| ["qst", "meta", "tracking"].contains(word))
        || title.contains("meta issue")
        || title.contains("tracking issue");
    !not_a_bug && issue.instruction().chars().count() <= max_chars
}

/// Whether the issue is of one of the `kinds` asked for with `--only`, such as
/// `BUG`: its title starts that way (`BUG: ...`), or one of its labels does
/// (`Bug`, `Regression` for `REGR`). A commit titled `BUG:` can close a cleanup
/// or a docs issue, and that is no bug report for an agent to fix.
pub fn of_kind(issue: &Issue, kinds: &[String]) -> bool {
    let head = issue
        .title
        .split_once(':')
        .map_or("", |(head, _)| head)
        .to_uppercase();
    let title_words: Vec<&str> = head
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|word| !word.is_empty())
        .collect();
    kinds.iter().any(|kind| {
        let kind = kind.to_uppercase();
        title_words.contains(&kind.as_str())
            || issue
                .labels
                .iter()
                .any(|label| label.to_uppercase().starts_with(&kind))
    })
}

/// Keeps the first candidate for each issue, which is the newest commit. Several
/// commits for one issue would count one problem as several tasks.
pub fn one_per_issue(candidates: Vec<Candidate>) -> Vec<Candidate> {
    let mut seen = Vec::new();
    candidates
        .into_iter()
        .filter(|candidate| {
            let new = !seen.contains(&candidate.issue.number);
            seen.push(candidate.issue.number);
            new
        })
        .collect()
}

/// `owner` and `name` of a GitHub repo, from `owner/name` or a GitHub URL.
pub fn parse_github(text: &str) -> Option<(String, String)> {
    let text = text.trim();
    let path = [
        "https://github.com/",
        "http://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .iter()
    .find_map(|prefix| text.strip_prefix(prefix))
    .or_else(|| (!text.contains(':') && !text.starts_with('/')).then_some(text))?;
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path.split_once('/')?;
    let word = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    // `../repo` is a path, and no GitHub owner starts with a dot or a dash.
    let plain =
        owner.starts_with(|c: char| c.is_ascii_alphanumeric()) && !matches!(name, "." | "..");
    (plain && word(owner) && word(name)).then(|| (owner.to_string(), name.to_string()))
}

/// The GitHub repo `repo` stands for: itself, or the `origin` of a local clone.
pub fn github_of(repo: &str) -> Result<(String, String)> {
    if let Some(found) = parse_github(repo)
        && !std::path::Path::new(repo).exists()
    {
        return Ok(found);
    }
    let origin = crate::checkout::run(
        crate::checkout::git().args(["-C", repo, "remote", "get-url", "origin"]),
    )
    .ok();
    origin
        .as_deref()
        .and_then(parse_github)
        .with_context(|| format!("{repo} is not a GitHub repo, so there are no issues to read"))
}

/// Issues of one GitHub repo, read with the `gh` command.
pub struct Gh {
    program: PathBuf,
    owner: String,
    name: String,
}

impl Gh {
    pub fn new(program: impl Into<PathBuf>, owner: &str, name: &str) -> Gh {
        Gh {
            program: program.into(),
            owner: owner.into(),
            name: name.into(),
        }
    }

    fn call(&self, args: &[String]) -> Result<std::result::Result<Value, String>> {
        let output = Command::new(&self.program)
            .args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .output()
            .with_context(|| {
                format!(
                    "could not start {}: install the GitHub CLI and run `gh auth login`",
                    self.program.display()
                )
            })?;
        // Ctrl+C reaches `gh` too, and it then fails with nothing to say.
        if crate::shell::interrupted() {
            bail!("interrupted");
        }
        if !output.status.success() {
            return Ok(Err(String::from_utf8_lossy(&output.stderr)
                .trim()
                .to_string()));
        }
        let json = serde_json::from_slice(&output.stdout).context("gh did not return JSON")?;
        Ok(Ok(json))
    }

    /// The issues a pull request says it closes.
    fn closing_issues(&self, number: u64) -> Result<Vec<Issue>> {
        const QUERY: &str = "query($owner: String!, $name: String!, $number: Int!) { \
            repository(owner: $owner, name: $name) { pullRequest(number: $number) { \
            closingIssuesReferences(first: 5) { nodes { number title body url \
            labels(first: 20) { nodes { name } } } } } } }";
        let args = [
            "api".to_string(),
            "graphql".into(),
            "-f".into(),
            format!("query={QUERY}"),
            "-F".into(),
            format!("owner={}", self.owner),
            "-F".into(),
            format!("name={}", self.name),
            "-F".into(),
            format!("number={number}"),
        ];
        match self.call(&args)? {
            Ok(json) => {
                let nodes =
                    &json["data"]["repository"]["pullRequest"]["closingIssuesReferences"]["nodes"];
                Ok(nodes
                    .as_array()
                    .map(|nodes| nodes.iter().filter_map(parse_issue).collect())
                    .unwrap_or_default())
            }
            Err(message) => bail!("gh could not read pull request #{number}: {message}"),
        }
    }
}

impl Source for Gh {
    fn look_up(&self, number: u64) -> Result<Found> {
        let path = format!("repos/{}/{}/issues/{number}", self.owner, self.name);
        match self.call(&["api".to_string(), path])? {
            Ok(json) if json.get("pull_request").is_some() => Ok(Found::PullRequest {
                closes: self.closing_issues(number)?,
            }),
            Ok(json) => Ok(parse_issue(&json).map_or(Found::Nothing, Found::Issue)),
            Err(message) if message.contains("Not Found") || message.contains("HTTP 404") => {
                Ok(Found::Nothing)
            }
            Err(message) => bail!("gh could not read #{number}: {message}"),
        }
    }
}

/// Remembers what a source answered in a file, so a run that stops can be
/// started again without asking for the same numbers twice. A failed lookup is
/// never remembered.
pub struct Cached<S> {
    inner: S,
    file: PathBuf,
    known: RefCell<HashMap<u64, Found>>,
}

#[derive(Serialize, Deserialize)]
struct Line {
    number: u64,
    found: Found,
}

impl<S: Source> Cached<S> {
    pub fn new(inner: S, file: &Path) -> Result<Self> {
        let mut known = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(file) {
            // A line cut short by a crash is just asked for again.
            for line in text
                .lines()
                .filter_map(|l| serde_json::from_str::<Line>(l).ok())
            {
                known.insert(line.number, line.found);
            }
        }
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        Ok(Cached {
            inner,
            file: file.to_path_buf(),
            known: RefCell::new(known),
        })
    }
}

impl<S: Source> Source for Cached<S> {
    fn look_up(&self, number: u64) -> Result<Found> {
        if let Some(found) = self.known.borrow().get(&number) {
            return Ok(found.clone());
        }
        let found = self.inner.look_up(number)?;
        let line = serde_json::to_string(&Line {
            number,
            found: found.clone(),
        })?;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.file)?;
        writeln!(file, "{line}")?;
        self.known.borrow_mut().insert(number, found.clone());
        Ok(found)
    }
}

/// An issue as either the REST API (`html_url`) or GraphQL (`url`) returns it.
fn parse_issue(json: &Value) -> Option<Issue> {
    let url = json["html_url"].as_str().or_else(|| json["url"].as_str())?;
    let title = json["title"].as_str()?;
    if title.trim().is_empty() {
        return None;
    }
    Some(Issue {
        number: json["number"].as_u64()?,
        title: title.to_string(),
        // An issue with no description has a null body.
        body: json["body"].as_str().unwrap_or_default().to_string(),
        url: url.to_string(),
        labels: label_names(json),
    })
}

/// The labels as the REST API (`[{"name": ..}]`) or GraphQL
/// (`{"nodes": [{"name": ..}]}`) returns them.
fn label_names(json: &Value) -> Vec<String> {
    let labels = &json["labels"];
    let list = labels["nodes"].as_array().or_else(|| labels.as_array());
    list.into_iter()
        .flatten()
        .filter_map(|label| label["name"].as_str().or_else(|| label.as_str()))
        .map(String::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn issue(number: u64) -> Issue {
        Issue {
            number,
            title: format!("issue {number}"),
            body: "text".into(),
            url: format!("https://example.com/{number}"),
            labels: Vec::new(),
        }
    }

    fn labelled(title: &str, labels: &[&str]) -> Issue {
        Issue {
            title: title.into(),
            labels: labels.iter().map(|label| label.to_string()).collect(),
            ..issue(1)
        }
    }

    #[test]
    fn an_issue_is_of_the_kind_by_its_title_or_its_label() {
        let kinds = ["BUG".to_string(), "REGR".to_string()];
        assert!(of_kind(&labelled("BUG: crash", &[]), &kinds));
        assert!(of_kind(
            &labelled("wrong result when masking", &["Bug", "Indexing"]),
            &kinds
        ));
        assert!(of_kind(
            &labelled("slower than 1.5", &["Regression"]),
            &kinds
        ));
        assert!(!of_kind(
            &labelled("CLN: merge corr and corrwith", &["Clean", "Enhancement"]),
            &kinds
        ));
        assert!(!of_kind(
            &labelled("DOC: float_format is wrong", &["Docs"]),
            &kinds
        ));
        assert!(!of_kind(
            &labelled("API: be stricter", &["API Design"]),
            &kinds
        ));
        assert!(!of_kind(&labelled("no prefix and no labels", &[]), &kinds));
        // `BUG` as a word in the title, but not before the colon, is no kind.
        assert!(!of_kind(
            &labelled("DOC: the BUG section", &["Docs"]),
            &kinds
        ));
    }

    #[test]
    fn labels_are_read_from_both_apis() {
        let rest = serde_json::json!({
            "number": 1, "title": "t", "html_url": "u",
            "labels": [{"name": "Bug"}, {"name": "Indexing"}]
        });
        assert_eq!(parse_issue(&rest).unwrap().labels, ["Bug", "Indexing"]);
        let graphql = serde_json::json!({
            "number": 1, "title": "t", "url": "u",
            "labels": {"nodes": [{"name": "Regression"}]}
        });
        assert_eq!(parse_issue(&graphql).unwrap().labels, ["Regression"]);
        let none = serde_json::json!({"number": 1, "title": "t", "url": "u"});
        assert!(parse_issue(&none).unwrap().labels.is_empty());
    }

    struct Fake(HashMap<u64, Result<Found, &'static str>>);

    impl Source for Fake {
        fn look_up(&self, number: u64) -> Result<Found> {
            match self.0.get(&number) {
                Some(Ok(Found::Issue(found))) => Ok(Found::Issue(issue(found.number))),
                Some(Ok(Found::PullRequest { closes })) => Ok(Found::PullRequest {
                    closes: closes.iter().map(|found| issue(found.number)).collect(),
                }),
                Some(Ok(Found::Nothing)) | None => Ok(Found::Nothing),
                Some(Err(message)) => bail!("{message}"),
            }
        }
    }

    #[test]
    fn a_commit_is_about_the_first_number_that_leads_to_an_issue() {
        let fake = Fake(HashMap::from([
            (1, Ok(Found::PullRequest { closes: vec![] })),
            (
                2,
                Ok(Found::PullRequest {
                    closes: vec![issue(20), issue(21)],
                }),
            ),
            (3, Ok(Found::Issue(issue(3)))),
            (5, Err("logged out")),
        ]));
        let about =
            |numbers: &[u64]| issue_for(numbers, &fake).map(|found| found.map(|i| i.number));
        // A pull request with no linked issue is not an issue, and neither is nothing.
        assert_eq!(about(&[1]).unwrap(), None);
        assert_eq!(about(&[4]).unwrap(), None);
        assert_eq!(about(&[]).unwrap(), None);
        // A pull request leads to the issue it closes, and an issue to itself.
        assert_eq!(about(&[2]).unwrap(), Some(20));
        assert_eq!(about(&[3]).unwrap(), Some(3));
        // The first number that leads somewhere wins.
        assert_eq!(about(&[1, 4, 3, 2]).unwrap(), Some(3));
        // A failed lookup is an error, not a missing issue that skips the commit.
        assert!(about(&[5]).is_err());
        assert!(about(&[1, 5]).is_err());
    }

    #[test]
    fn github_repos_are_recognised() {
        let expected = Some(("owner".to_string(), "name".to_string()));
        for text in [
            "owner/name",
            "https://github.com/owner/name",
            "https://github.com/owner/name.git",
            "https://github.com/owner/name/",
            "git@github.com:owner/name.git",
            "ssh://git@github.com/owner/name.git",
        ] {
            assert_eq!(parse_github(text), expected, "{text}");
        }
        for text in [
            "",
            "name",
            "/tmp/repo",
            "../repo",
            "https://gitlab.com/owner/name",
            "a/b/c",
            "--x/y",
        ] {
            assert_eq!(parse_github(text), None, "{text}");
        }
    }

    #[test]
    fn gh_answers_become_issues_pull_requests_or_errors() {
        let dir = tempfile::TempDir::new().unwrap();
        let script = dir.path().join("gh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
case "$*" in
  "api repos/o/n/issues/1") echo '{"number":1,"title":"Crash","body":null,"html_url":"https://github.com/o/n/issues/1"}';;
  "api repos/o/n/issues/2") echo '{"number":2,"title":"A fix","body":"x","html_url":"u","pull_request":{}}';;
  "api graphql"*) echo '{"data":{"repository":{"pullRequest":{"closingIssuesReferences":{"nodes":[{"number":9,"title":"Real bug","body":"It breaks","url":"https://github.com/o/n/issues/9"}]}}}}}';;
  "api repos/o/n/issues/3") echo "gh: Not Found (HTTP 404)" >&2; exit 1;;
  *) echo "gh: HTTP 401: Bad credentials" >&2; exit 1;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let gh = Gh::new(&script, "o", "n");

        // An issue with no description has a null body.
        let Found::Issue(found) = gh.look_up(1).unwrap() else {
            panic!("not an issue")
        };
        assert_eq!(
            (found.number, found.instruction()),
            (1, "Crash".to_string())
        );
        // A pull request leads to the issue it closes.
        let Found::PullRequest { closes } = gh.look_up(2).unwrap() else {
            panic!("not a pull request")
        };
        assert_eq!(closes[0].number, 9);
        assert_eq!(closes[0].instruction(), "Real bug\n\nIt breaks");
        let windows = Issue {
            body: "a\r\nb\r\n".into(),
            ..issue(1)
        };
        assert_eq!(windows.instruction(), "issue 1\n\na\nb");
        assert!(matches!(gh.look_up(3).unwrap(), Found::Nothing));
        // Being logged out is an error, and must not look like a missing issue.
        assert!(
            gh.look_up(4)
                .unwrap_err()
                .to_string()
                .contains("Bad credentials")
        );
        let missing = Gh::new(dir.path().join("no-gh"), "o", "n");
        assert!(
            missing
                .look_up(1)
                .unwrap_err()
                .to_string()
                .contains("gh auth login")
        );
    }

    #[test]
    fn answers_are_remembered_across_runs_but_failures_are_not() {
        use std::cell::Cell;

        struct Counting<'a>(&'a Cell<u32>);
        impl Source for Counting<'_> {
            fn look_up(&self, number: u64) -> Result<Found> {
                self.0.set(self.0.get() + 1);
                match number {
                    1 => Ok(Found::Issue(issue(1))),
                    2 => Ok(Found::Nothing),
                    _ => bail!("logged out"),
                }
            }
        }

        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("deep/cache.jsonl");
        let calls = Cell::new(0);
        let cache = Cached::new(Counting(&calls), &file).unwrap();
        for _ in 0..2 {
            assert_eq!(
                match cache.look_up(1).unwrap() {
                    Found::Issue(found) => found.number,
                    other => panic!("{other:?}"),
                },
                1
            );
            assert!(matches!(cache.look_up(2).unwrap(), Found::Nothing));
        }
        assert_eq!(calls.get(), 2);
        // A failed lookup is asked again.
        assert!(cache.look_up(3).is_err() && cache.look_up(3).is_err());
        assert_eq!(calls.get(), 4);
        // A new run with a line cut short by a crash still reads the rest.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(b"{\"number\":9,\"fo")
            .unwrap();
        let again = Cached::new(Counting(&calls), &file).unwrap();
        assert!(matches!(again.look_up(1).unwrap(), Found::Issue(_)));
        assert_eq!(calls.get(), 4);
    }

    #[test]
    fn only_usable_issues_are_kept_one_for_each() {
        let with = |number: u64, title: &str, body: &str| Issue {
            number,
            title: title.into(),
            body: body.into(),
            url: String::new(),
            labels: Vec::new(),
        };
        for (title, usable_at_100) in [
            ("BUG: crash", true),
            ("QST: why does this crash", false),
            ("Meta issue: SAS parser", false),
            ("ENH: tracking issue for x", false),
            ("DOC: what is a question", true),
        ] {
            assert_eq!(usable(&with(1, title, ""), 100), usable_at_100, "{title}");
        }
        // The title and the body count towards the length.
        assert!(usable(&with(1, "t", &"x".repeat(97)), 100));
        assert!(!usable(&with(1, "t", &"x".repeat(98)), 100));

        let candidate = |sha: &str, number: u64| Candidate {
            commit: Commit {
                sha: sha.into(),
                parent: String::new(),
                message: String::new(),
                files: Vec::new(),
            },
            issue: issue(number),
        };
        let kept = one_per_issue(vec![
            candidate("new", 5),
            candidate("x", 6),
            candidate("old", 5),
        ]);
        let shas: Vec<&str> = kept.iter().map(|c| c.commit.sha.as_str()).collect();
        assert_eq!(shas, ["new", "x"]);
    }
}
