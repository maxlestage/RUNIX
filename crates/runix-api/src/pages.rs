//! Filtering and pagination of a list of the API (spec §18): `GET /api/v1/pipelines`
//! narrowed by `?project=`, `branch=`, `name=`, `state=`, `since=` (and `GET /api/v1/artifacts`,
//! by `artifact=` too), and cut into pages by
//! `?page=` and `per_page=`. The number of what the filters keep is said in
//! `X-Total-Count`, and the pages around in a `Link` header (`first`, `prev`, `next`,
//! `last`, RFC 8288), the filters kept. Without `page` nor `per_page`, the whole list, as
//! it always was.

use axum::http::{HeaderMap, HeaderValue, StatusCode};
use runix_executor::Outcome;
use serde::Deserialize;

use crate::Refusal;

/// The most a page holds.
pub(crate) const MOST: usize = 100;
/// A page, when only `page` is given.
pub(crate) const DEFAULT: usize = 30;

/// The states a pipeline is in, for `?state=`.
pub(crate) const STATES: [&str; 7] = [
    "running",
    "paused",
    "passed",
    "failed",
    "hybrid",
    "waiting",
    "cancelled",
];

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct Listed {
    /// `owner/name`, as `runix project list` says it.
    project: Option<String>,
    branch: Option<String>,
    /// The name of the pipeline.
    name: Option<String>,
    /// One of [`STATES`].
    state: Option<String>,
    /// Milliseconds since 1970: not the pipelines that were over before.
    since: Option<u64>,
    /// The name of an artifact (`GET /api/v1/artifacts`).
    artifact: Option<String>,
    /// Without what the reports of the jobs hold, nor the files of their artifacts.
    #[serde(default)]
    pub(crate) brief: bool,
    /// From 1.
    page: Option<usize>,
    per_page: Option<usize>,
}

/// The state of a pipeline in a word, as `?state=` names it.
pub(crate) fn state(outcome: Option<Outcome>, paused: bool) -> &'static str {
    match outcome {
        None if paused => "paused",
        None => "running",
        Some(Outcome::Passed) => "passed",
        Some(Outcome::Failed) => "failed",
        Some(Outcome::Hybrid) => "hybrid",
        Some(Outcome::Waiting) => "waiting",
        Some(Outcome::Cancelled) => "cancelled",
    }
}

impl Listed {
    /// 400 for a state that is none, a page 0, a page of 0 or more than [`MOST`].
    pub(crate) fn check(&self) -> Result<(), Refusal> {
        let bad = |why: String| Err(crate::refuse(StatusCode::BAD_REQUEST, why));
        if let Some(s) = &self.state
            && !STATES.contains(&s.as_str())
        {
            return bad(format!("state `{s}`: one of {}", STATES.join(", ")));
        }
        if self.page == Some(0) {
            return bad("page: from 1".into());
        }
        if let Some(n) = self.per_page
            && !(1..=MOST).contains(&n)
        {
            return bad(format!("per_page: from 1 to {MOST}"));
        }
        Ok(())
    }

    /// Whether a pipeline of `repository`, for `branch`, named `name`, in `state` (asked
    /// for last), is kept by the filters.
    pub(crate) fn keeps(
        &self,
        repository: &str,
        branch: Option<&str>,
        name: &str,
        state: impl FnOnce() -> &'static str,
    ) -> bool {
        self.project
            .as_deref()
            .is_none_or(|p| runix_auth::project_of(repository) == p.trim_matches('/'))
            && self.branch.as_deref().is_none_or(|b| branch == Some(b))
            && self.name.as_deref().is_none_or(|n| n == name)
            && self.state.as_deref().is_none_or(|s| s == state())
    }

    /// Whether a pipeline is kept by `?since=`: `over`, when its last job ended if none is
    /// left to end.
    pub(crate) fn recent(&self, over: impl FnOnce() -> Option<u64>) -> bool {
        self.since
            .is_none_or(|since| over().is_none_or(|over| over >= since))
    }

    /// Whether the whole list is asked for, not a page of it.
    pub(crate) fn whole(&self) -> bool {
        self.page.is_none() && self.per_page.is_none()
    }

    /// Whether an artifact of that name is kept by `?artifact=`.
    pub(crate) fn keeps_artifact(&self, name: &str) -> bool {
        self.artifact.as_deref().is_none_or(|a| a == name)
    }

    /// The page asked for of `all` (what the filters kept), and the headers that say how
    /// many there are and where the other pages are.
    pub(crate) fn page<T>(&self, path: &str, mut all: Vec<T>) -> (Vec<T>, HeaderMap) {
        let mut headers = HeaderMap::new();
        headers.insert("x-total-count", HeaderValue::from(all.len()));
        if self.whole() {
            return (all, headers);
        }
        let per_page = self.per_page.unwrap_or(DEFAULT);
        let page = self.page.unwrap_or(1);
        let last = all.len().div_ceil(per_page).max(1);
        let from = (page - 1).saturating_mul(per_page).min(all.len());
        let to = from.saturating_add(per_page).min(all.len());
        let kept: Vec<T> = all.drain(from..to).collect();
        let link = |n: usize, rel: &str| {
            let mut query = Vec::new();
            for (key, value) in [
                ("project", &self.project),
                ("branch", &self.branch),
                ("name", &self.name),
                ("state", &self.state),
                ("artifact", &self.artifact),
            ] {
                if let Some(v) = value {
                    query.push(format!("{key}={}", encode(v)));
                }
            }
            if let Some(since) = self.since {
                query.push(format!("since={since}"));
            }
            if self.brief {
                query.push("brief=true".to_owned());
            }
            query.push(format!("page={n}"));
            query.push(format!("per_page={per_page}"));
            format!("<{path}?{}>; rel=\"{rel}\"", query.join("&"))
        };
        let mut links = vec![link(1, "first")];
        if page > 1 {
            links.push(link((page - 1).min(last), "prev"));
        }
        if page < last {
            links.push(link(page + 1, "next"));
        }
        links.push(link(last, "last"));
        if let Ok(v) = HeaderValue::from_str(&links.join(", ")) {
            headers.insert("link", v);
        }
        (kept, headers)
    }
}

/// A value in a query: what is not a letter, a digit or `-._~` percent-encoded.
fn encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_says_the_others_and_keeps_the_filters() {
        let listed = Listed {
            branch: Some("feature/a b".into()),
            page: Some(2),
            per_page: Some(2),
            ..Listed::default()
        };
        let (page, headers) = listed.page("/api/v1/pipelines", vec![1, 2, 3, 4, 5]);
        assert_eq!(page, [3, 4]);
        assert_eq!(headers["x-total-count"], "5");
        let q = "branch=feature%2Fa%20b";
        assert_eq!(
            headers["link"],
            format!(
                "</api/v1/pipelines?{q}&page=1&per_page=2>; rel=\"first\", \
                 </api/v1/pipelines?{q}&page=1&per_page=2>; rel=\"prev\", \
                 </api/v1/pipelines?{q}&page=3&per_page=2>; rel=\"next\", \
                 </api/v1/pipelines?{q}&page=3&per_page=2>; rel=\"last\""
            )
        );
        // Asked without the reports, the other pages are too.
        let brief = Listed {
            brief: true,
            page: Some(1),
            ..Listed::default()
        };
        let link = brief.page("/p", vec![1]).1["link"].clone();
        assert!(link.to_str().unwrap().starts_with("</p?brief=true&page=1&"));
        // Beyond the last page: empty, its previous is the last.
        let beyond = Listed {
            page: Some(9),
            per_page: Some(2),
            ..Listed::default()
        };
        let (page, headers) = beyond.page("/p", vec![1, 2, 3]);
        assert!(page.is_empty());
        assert!(
            headers["link"]
                .to_str()
                .unwrap()
                .contains("</p?page=2&per_page=2>; rel=\"prev\"")
        );
        // No page asked: all of it, no link.
        let (page, headers) = Listed::default().page("/p", vec![1, 2, 3]);
        assert_eq!(page.len(), 3);
        assert!(headers.get("link").is_none());
        // Nothing at all: one page, empty.
        let (page, headers) = Listed {
            page: Some(1),
            ..Listed::default()
        }
        .page("/p", Vec::<u8>::new());
        assert!(page.is_empty());
        assert_eq!(
            headers["link"],
            "</p?page=1&per_page=30>; rel=\"first\", </p?page=1&per_page=30>; rel=\"last\""
        );
    }

    #[test]
    fn what_cannot_be_asked_is_refused() {
        for listed in [
            Listed {
                state: Some("green".into()),
                ..Listed::default()
            },
            Listed {
                page: Some(0),
                ..Listed::default()
            },
            Listed {
                per_page: Some(101),
                ..Listed::default()
            },
            Listed {
                per_page: Some(0),
                ..Listed::default()
            },
        ] {
            assert!(listed.check().is_err(), "{listed:?}");
        }
        let project = Listed {
            project: Some("acme/app".into()),
            state: Some("passed".into()),
            ..Listed::default()
        };
        assert!(project.check().is_ok());
        assert!(project.keeps("https://github.com/acme/app.git", None, "ci", || "passed"));
        assert!(project.keeps(
            "git@github.com:acme/app.git",
            Some("main"),
            "x",
            || "passed"
        ));
        assert!(!project.keeps("https://github.com/acme/web.git", None, "ci", || "passed"));
        assert!(!project.keeps("https://github.com/acme/app.git", None, "ci", || "failed"));
    }
}
