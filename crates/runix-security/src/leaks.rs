//! Secrets that leak: credentials of known services, recognised by their format, in the
//! files of a project, in its Git history, and in the logs of the jobs. What is found is
//! never shown whole: only its first characters, its length and the rule that found it.
//! A line that holds a known false positive is ignored with `runix:allow` on it.

use std::hash::{BuildHasher, RandomState};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use aho_corasick::AhoCorasick;
use regex::Regex;

/// A rule: its name, the texts one of which is in all it finds, and the pattern of what it
/// finds. Only formats that a service gives to
/// its credentials and to nothing else: no word such as `password`, no guess from how a
/// text looks. `\b{end-half}`: no letter nor digit after, a credential may end with `-`.
const RULES: [(&str, &[&str], &str); 49] = [
    ("runix-token", &["rnx_"], r"\brnx_[0-9a-f]{64}\b"),
    (
        "aws-access-key-id",
        &["AKIA", "ASIA", "ABIA", "ACCA"],
        r"\b(?:AKIA|ASIA|ABIA|ACCA)[0-9A-Z]{16}\b",
    ),
    // Those of an application may hold a signed text, with its `.`, `_` and `-`.
    (
        "github-token",
        &["ghp_", "gho_", "ghu_", "ghs_", "ghr_"],
        r"gh[pousr]_[0-9A-Za-z][0-9A-Za-z_.\-]{34,}[0-9A-Za-z_\-]",
    ),
    (
        "github-fine-grained-token",
        &["github_pat_"],
        r"github_pat_[0-9A-Za-z_]{82}\b{end-half}",
    ),
    // Of a person, a deployment, a runner, a trigger, a job, an agent…; the newer ones say
    // where they go after a `.`.
    (
        "gitlab-token",
        &[
            "glpat-", "gldt-", "glrt-", "glrtr-", "glptt-", "glcbt-", "glft-", "glffct-", "glimt-",
            "glagent-", "gloas-", "glsoat-",
        ],
        r"\bgl(?:pat|dt|rt|rtr|ptt|cbt|ft|ffct|imt|agent|oas|soat)-[0-9A-Za-z_\-]{20,300}(?:\.[0-9a-z]{2}\.[0-9a-z]{9}|\.[0-9a-z]{9})?\b{end-half}",
    ),
    (
        "gitlab-runner-registration-token",
        &["GR1348941"],
        r"\bGR1348941[0-9A-Za-z_\-]{20}\b{end-half}",
    ),
    (
        "slack-token",
        &["xox"],
        r"\bxox[abeoprs]-[0-9A-Za-z\-]{10,}",
    ),
    (
        "slack-app-token",
        &["xapp-"],
        r"\bxapp-[0-9]-[0-9A-Z]+-[0-9]+-[0-9A-Za-z]{20,}",
    ),
    (
        "slack-webhook",
        &["hooks.slack.com/"],
        r"hooks\.slack\.com/(?:services|workflows|triggers)/[0-9A-Za-z+/]{43,56}",
    ),
    (
        "stripe-live-key",
        &["k_live_"],
        r"\b[rs]k_live_[0-9A-Za-z]{24,}\b",
    ),
    (
        "google-api-key",
        &["AIza"],
        r"\bAIza[0-9A-Za-z_\-]{35}\b{end-half}",
    ),
    (
        "google-client-secret",
        &["GOCSPX-"],
        r"\bGOCSPX-[0-9A-Za-z_\-]{28}\b{end-half}",
    ),
    ("npm-token", &["npm_"], r"npm_[0-9A-Za-z]{36}\b"),
    (
        "pypi-token",
        &["pypi-Ag"],
        r"pypi-(?:AgEIcHlwaS5vcmc|AgENdGVzdC5weXBpLm9yZw)[0-9A-Za-z_\-]{50,}",
    ),
    ("crates-io-token", &["cio"], r"\bcio[0-9A-Za-z]{32}\b"),
    ("rubygems-token", &["rubygems_"], r"rubygems_[0-9a-f]{48}\b"),
    ("nuget-api-key", &["oy2"], r"\boy2[0-9a-z]{43}\b"),
    (
        "docker-hub-token",
        &["dckr_"],
        r"dckr_[op]at_[0-9A-Za-z_\-]{27,}",
    ),
    (
        "openssh-or-pem-private-key",
        &["PRIVATE KEY"],
        r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |ENCRYPTED |PGP )?PRIVATE KEY(?: BLOCK)?-----",
    ),
    (
        "age-secret-key",
        &["AGE-SECRET-KEY-1"],
        r"AGE-SECRET-KEY-1[0-9A-Z]{58}\b",
    ),
    (
        "sendgrid-api-key",
        &["SG."],
        r"\bSG\.[0-9A-Za-z_\-]{22}\.[0-9A-Za-z_\-]{43}\b{end-half}",
    ),
    (
        "brevo-api-key",
        &["xkeysib-"],
        r"\bxkeysib-[0-9a-f]{64}-[0-9A-Za-z]{16}\b",
    ),
    (
        "mailchimp-api-key",
        &["-us"],
        r"\b[0-9a-f]{32}-us[0-9]{1,2}\b",
    ),
    ("twilio-api-key", &["SK"], r"\bSK[0-9a-f]{32}\b"),
    (
        "telegram-bot-token",
        &[":AA"],
        r"\b[0-9]{8,10}:AA[0-9A-Za-z_\-]{33}\b{end-half}",
    ),
    (
        "discord-webhook",
        &["/api/webhooks/"],
        r"discord(?:app)?\.com/api/webhooks/[0-9]{17,20}/[0-9A-Za-z_\-]{60,}",
    ),
    (
        "azure-storage-key",
        &["AccountKey="],
        r"\bAccountKey=[0-9A-Za-z+/]{86}==",
    ),
    (
        "azure-client-secret",
        &["Q~"],
        r"\b[0-9A-Za-z_~.]{3}[0-9]Q~[0-9A-Za-z_~.\-]{31,34}\b{end-half}",
    ),
    (
        "alibaba-access-key-id",
        &["LTAI"],
        r"\bLTAI[0-9A-Za-z]{20}\b",
    ),
    (
        "digitalocean-token",
        &["doo_v1_", "dop_v1_", "dor_v1_"],
        r"\bdo[opr]_v1_[0-9a-f]{64}\b",
    ),
    (
        "heroku-api-key",
        &["HRKU-AA"],
        r"\bHRKU-AA[0-9A-Za-z_\-]{58}\b{end-half}",
    ),
    (
        "fly-io-token",
        &["fo1_", "fm1a_", "fm1r_", "fm2_"],
        r"\b(?:fo1_[0-9A-Za-z_\-]{43}\b{end-half}|fm(?:1[ar]|2)_[0-9A-Za-z+/]{100,}={0,3})",
    ),
    (
        "cloudflare-origin-ca-key",
        &["v1.0-"],
        r"\bv1\.0-[0-9a-f]{24}-[0-9a-f]{146}\b",
    ),
    (
        "vault-token",
        &["hvb.", "hvs.", "hvr."],
        r"\bhv[bsr]\.[0-9A-Za-z_\-]{90,300}",
    ),
    (
        "terraform-cloud-token",
        &[".atlasv1."],
        r"\b[0-9A-Za-z]{14}\.atlasv1\.[0-9A-Za-z_=\-]{60,70}",
    ),
    ("pulumi-token", &["pul-"], r"\bpul-[0-9a-f]{40}\b"),
    (
        "doppler-token",
        &["dp."],
        r"\bdp\.(?:pt|st|ct|sa|scim|audit)\.(?:[0-9a-z_\-]{2,35}\.)?[0-9A-Za-z]{40,44}\b",
    ),
    ("databricks-token", &["dapi"], r"\bdapi[0-9a-f]{32}\b"),
    (
        "planetscale-token",
        &["pscale_"],
        r"\bpscale_(?:tkn|oauth|pw)_[0-9A-Za-z_=.\-]{32,64}",
    ),
    (
        "grafana-token",
        &["glsa_", "glc_"],
        r"\b(?:glsa_[0-9A-Za-z]{32}_[0-9A-Fa-f]{8}\b|glc_[0-9A-Za-z+/]{32,400}={0,3})",
    ),
    (
        "sentry-token",
        &["sntryu_", "sntrys_"],
        r"\b(?:sntryu_[0-9a-f]{64}\b|sntrys_eyJ[0-9A-Za-z+/=]{20,400}_[0-9A-Za-z+/]{43})",
    ),
    (
        "postman-api-key",
        &["PMAK-"],
        r"\bPMAK-[0-9a-f]{24}-[0-9a-f]{34}\b",
    ),
    (
        "linear-api-key",
        &["lin_api_"],
        r"\blin_api_[0-9A-Za-z]{40}\b",
    ),
    (
        "notion-token",
        &["ntn_"],
        r"\bntn_[0-9]{11}[0-9A-Za-z]{35}\b",
    ),
    (
        "airtable-token",
        &["pat"],
        r"\bpat[0-9A-Za-z]{14}\.[0-9a-f]{64}\b",
    ),
    (
        "shopify-token",
        &["shpat_", "shpca_", "shppa_", "shpss_"],
        r"\bshp(?:at|ca|pa|ss)_[0-9A-Fa-f]{32}\b",
    ),
    (
        "hugging-face-token",
        &["hf_", "api_org_"],
        r"\b(?:hf|api_org)_[A-Za-z]{34}\b",
    ),
    (
        "openai-api-key",
        &["T3BlbkFJ"],
        r"\bsk-(?:(?:proj|svcacct|admin)-)?[0-9A-Za-z_\-]{20,74}T3BlbkFJ[0-9A-Za-z_\-]{20,74}",
    ),
    (
        "sk-ant-api-key",
        &["sk-ant-"],
        r"\bsk-ant-(?:api|admin|oat)[0-9]{2}-[0-9A-Za-z_\-]{80,}",
    ),
];

struct Compiled {
    /// The texts of all the rules, looked for at once: most lines hold none.
    texts: AhoCorasick,
    /// The rule of each of them.
    of: Vec<usize>,
    patterns: Vec<Regex>,
}

static COMPILED: LazyLock<Compiled> = LazyLock::new(|| {
    let texts = (RULES.iter().enumerate())
        .flat_map(|(n, (_, texts, _))| texts.iter().map(move |text| (n, *text)));
    let (of, texts): (Vec<usize>, Vec<&str>) = texts.unzip();
    Compiled {
        texts: AhoCorasick::new(texts).expect("texts"),
        of,
        // `\b` and the like of ASCII: those of Unicode are much slower.
        patterns: (RULES.iter())
            .map(|(_, _, pattern)| Regex::new(&format!("(?-u){pattern}")).expect("a valid rule"))
            .collect(),
    }
});

/// The rules that may find something in a line, and their patterns.
fn worth_asking(text: &str) -> impl Iterator<Item = (&'static str, &'static Regex)> {
    let rules = &*COMPILED;
    let mut worth = [false; RULES.len()];
    for found in rules.texts.find_overlapping_iter(text) {
        worth[rules.of[found.pattern().as_usize()]] = true;
    }
    (worth.into_iter().enumerate())
        .filter(|(_, worth)| *worth)
        .map(|(n, _)| (RULES[n].0, &rules.patterns[n]))
}

/// The marker that ignores a line.
pub const ALLOW: &str = "runix:allow";

/// A secret found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leak {
    pub rule: &'static str,
    /// The file, relative to the project; or the job, for a log.
    pub file: String,
    /// From 1.
    pub line: usize,
    /// The commit that added it, when found in the history.
    pub commit: Option<String>,
    /// Its first characters and its length: never the secret.
    pub excerpt: String,
}

fn excerpt(secret: &str) -> String {
    let head: String = secret.chars().take(4).collect();
    format!("{head}… ({} characters)", secret.chars().count())
}

/// The secrets of one line, whole: for this module alone.
fn whole(text: &str) -> Vec<(&'static str, &str)> {
    if text.contains(ALLOW) {
        return Vec::new();
    }
    worth_asking(text)
        .flat_map(|(rule, re)| re.find_iter(text).map(move |m| (rule, m.as_str())))
        .collect()
}

/// The secrets of one line: rule and excerpt.
pub fn in_line(text: &str) -> Vec<(&'static str, String)> {
    (whole(text).into_iter())
        .map(|(rule, secret)| (rule, excerpt(secret)))
        .collect()
}

/// The line with every secret replaced by `[redacted: RULE]`, and the rules that hit.
pub fn redact(text: &str) -> (String, Vec<&'static str>) {
    if text.contains(ALLOW) {
        return (text.to_owned(), Vec::new());
    }
    let mut out = text.to_owned();
    let mut hits = Vec::new();
    for (rule, re) in worth_asking(text) {
        if re.is_match(&out) {
            hits.push(rule);
            out = re
                .replace_all(&out, format!("[redacted: {rule}]"))
                .into_owned();
        }
    }
    (out, hits)
}

/// The secrets of a text, line by line.
pub fn in_text(file: &str, text: &str) -> Vec<Leak> {
    if !COMPILED.texts.is_match(text) {
        return Vec::new();
    }
    text.lines()
        .enumerate()
        .flat_map(|(n, line)| {
            in_line(line).into_iter().map(move |(rule, excerpt)| Leak {
                rule,
                file: file.to_owned(),
                line: n + 1,
                commit: None,
                excerpt,
            })
        })
        .collect()
}

/// A name as Git gives it: any bytes, where the system takes them.
fn named(name: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(name).into()
    }
    #[cfg(not(unix))]
    {
        String::from_utf8_lossy(name).into_owned().into()
    }
}

/// The files of a project: those Git knows or would add, in a repository; all of them
/// otherwise.
pub(crate) fn files(root: &Path) -> Vec<PathBuf> {
    let listed = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(root)
        .output()
        .ok()
        .filter(|o| o.status.success());
    if let Some(out) = listed {
        return out
            .stdout
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(named)
            .collect();
    }
    fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if entry.file_name() != ".git" {
                    walk(root, &path, out);
                }
            } else if let Ok(relative) = path.strip_prefix(root) {
                out.push(relative.to_owned());
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// The secrets in the files of a project (text files up to 5 MB).
pub fn in_tree(root: &Path) -> Vec<Leak> {
    let files = files(root);
    let next = AtomicUsize::new(0);
    let look = || {
        let mut found = Vec::new();
        while let Some(relative) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
            let path = root.join(relative);
            let read = std::fs::metadata(&path)
                .ok()
                .filter(|meta| meta.is_file() && meta.len() <= 5 << 20)
                .and_then(|_| std::fs::read(&path).ok())
                .filter(|bytes| !bytes.contains(&0));
            if let Some(bytes) = read {
                let text = String::from_utf8_lossy(&bytes);
                found.extend(in_text(&relative.display().to_string(), &text));
            }
        }
        found
    };
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let mut leaks: Vec<Leak> = std::thread::scope(|scope| {
        let all: Vec<_> = (0..threads.min(files.len()))
            .map(|_| scope.spawn(look))
            .collect();
        all.into_iter()
            .flat_map(|t| t.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    });
    leaks.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    leaks
}

/// The secrets ever added in the history of a Git repository, on every branch, with
/// the commit that added each one (even when a later commit removed it).
pub fn in_history(root: &Path) -> Result<Vec<Leak>, String> {
    // Whatever the settings of who asks: the names of the files as they are, after `b/`.
    let mut git = Command::new("git")
        .args(["-c", "core.quotePath=false", "log", "--all", "-p"])
        .args(["--no-color", "--no-ext-diff", "--no-textconv"])
        .args(["--src-prefix=a/", "--dst-prefix=b/", "--format=commit %H"])
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git: {e}"))?;
    // Read apart: a pipe that is full would stop it.
    let mut errors = git.stderr.take().ok_or("git: no output")?;
    let errors = std::thread::spawn(move || {
        let mut said = Vec::new();
        let _ = errors.read_to_end(&mut said);
        said
    });
    let mut rows = BufReader::new(git.stdout.take().ok_or("git: no output")?);
    // Each with what tells it apart from another of the same start and length.
    let mut leaks: Vec<(Leak, u64)> = Vec::new();
    let hash = RandomState::new();
    let (mut commit, mut file, mut line) = (String::new(), String::new(), 0usize);
    let mut row = Vec::new();
    loop {
        row.clear();
        // As it comes: the history of a large project does not fit in memory.
        if rows
            .read_until(b'\n', &mut row)
            .map_err(|e| format!("git: {e}"))?
            == 0
        {
            break;
        }
        let row = String::from_utf8_lossy(&row);
        let row = row.trim_end_matches(['\n', '\r']);
        if let Some(c) = row.strip_prefix("commit ") {
            commit = c.to_owned();
        } else if let Some(f) = row.strip_prefix("+++ b/") {
            // Git ends with a tab a name that holds a space.
            file = f.trim_end_matches('\t').to_owned();
        } else if row.starts_with("+++ ") {
            file.clear();
        } else if let Some(hunk) = row.strip_prefix("@@ ") {
            // `@@ -a,b +c,d @@`: the next added line is line c.
            line = hunk
                .split_whitespace()
                .find_map(|p| p.strip_prefix('+'))
                .and_then(|p| p.split(',').next()?.parse().ok())
                .unwrap_or(1);
        } else if let Some(added) = row.strip_prefix('+') {
            for (rule, secret) in whole(added) {
                let leak = Leak {
                    rule,
                    file: file.clone(),
                    line,
                    commit: Some(commit.clone()),
                    excerpt: excerpt(secret),
                };
                leaks.push((leak, hash.hash_one(secret)));
            }
            line += 1;
        } else if row.starts_with(' ') {
            line += 1;
        }
    }
    let status = git.wait().map_err(|e| format!("git: {e}"))?;
    if !status.success() {
        let said = errors.join().unwrap_or_default();
        return Err(String::from_utf8_lossy(&said).trim().to_owned());
    }
    // A secret added once and kept: once, at the commit that added it (the oldest).
    leaks.reverse();
    let mut seen = std::collections::BTreeSet::new();
    leaks.retain(|(l, secret)| seen.insert((l.rule, l.file.clone(), *secret)));
    leaks.reverse();
    Ok(leaks.into_iter().map(|(leak, _)| leak).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Built from parts: no complete credential sits in this file.
    fn aws() -> String {
        format!("AKIA{}", "IOSFODNN7EXAMPLE")
    }

    #[test]
    fn known_formats_are_found_and_never_shown_whole() {
        let line = format!("export AWS_ACCESS_KEY_ID={}", aws());
        let found = in_line(&line);
        assert_eq!(
            found,
            [("aws-access-key-id", "AKIA… (20 characters)".to_owned())]
        );
        let github = format!("token: ghp_{}", "a".repeat(36));
        assert_eq!(in_line(&github)[0].0, "github-token");
        let key = format!("-----BEGIN {}PRIVATE KEY-----", "OPENSSH ");
        assert_eq!(in_line(&key)[0].0, "openssh-or-pem-private-key");
        assert!(in_line("nothing here, AKIA is a word").is_empty());
        assert!(in_line(&format!("{} # runix:allow", aws())).is_empty());
        let (clean, hits) = redact(&line);
        assert_eq!(
            clean,
            "export AWS_ACCESS_KEY_ID=[redacted: aws-access-key-id]"
        );
        assert_eq!(hits, ["aws-access-key-id"]);
    }

    /// Each rule and what its service gives, made here: a start, then what follows of an
    /// alphabet and a length, `-` last where it may be.
    #[test]
    fn every_rule_finds_what_its_service_gives() {
        const HEX: &str = "0a1b2c3d4e5f6789";
        const ALL: &str = "aB3dE6gH9jK2mN5pQ8rS1tU4vW7xY0z";
        const URL: &str = "aB3_dE6gH9jK2mN5pQ8rS1tU4-vW7xY0z";
        const LOW: &str = "a3b6c9d2e5f8g1h4";
        const UP: &str = "A3B6C9D2E5F8G4H7";
        let of = |alphabet: &str, n: usize| alphabet.chars().cycle().take(n).collect::<String>();
        let ends = |alphabet: &str, n: usize| format!("{}-", of(alphabet, n - 1));
        let given = [
            ("runix-token", format!("rnx_{}", of(HEX, 64))),
            ("aws-access-key-id", format!("ASIA{}", of(UP, 16))),
            ("github-token", format!("ghp_{}", of(ALL, 36))),
            (
                "github-token",
                format!("ghs_12345_{}.{}", of(ALL, 200), ends(URL, 300)),
            ),
            (
                "github-fine-grained-token",
                format!("github_pat_{}", of(ALL, 82)),
            ),
            ("gitlab-token", format!("glpat-{}", ends(URL, 20))),
            (
                "gitlab-token",
                format!("glpat-{}.01.{}", of(URL, 40), of(LOW, 9)),
            ),
            (
                "gitlab-token",
                format!("glrt-t1_{}.{}", of(URL, 27), of(LOW, 9)),
            ),
            ("gitlab-token", format!("glcbt-64_{}", of(URL, 20))),
            (
                "gitlab-runner-registration-token",
                format!("GR1348941{}", of(URL, 20)),
            ),
            ("slack-token", format!("xoxb-{}", of("123456789012-", 40))),
            (
                "slack-app-token",
                format!("xapp-1-A0{}-123-{}", of(UP, 9), of(HEX, 64)),
            ),
            (
                "slack-webhook",
                format!("hooks.slack.com/services/T0/B0/{}", of(ALL, 40)),
            ),
            ("stripe-live-key", format!("sk_live_{}", of(ALL, 99))),
            ("google-api-key", format!("AIza{}", ends(URL, 35))),
            ("google-client-secret", format!("GOCSPX-{}", of(URL, 28))),
            ("npm-token", format!("npm_{}", of(ALL, 36))),
            (
                "pypi-token",
                format!("pypi-AgEIcHlwaS5vcmc{}", of(URL, 150)),
            ),
            ("crates-io-token", format!("cio{}", of(ALL, 32))),
            ("rubygems-token", format!("rubygems_{}", of(HEX, 48))),
            ("nuget-api-key", format!("oy2{}", of(LOW, 43))),
            ("docker-hub-token", format!("dckr_pat_{}", of(URL, 27))),
            ("age-secret-key", format!("AGE-SECRET-KEY-1{}", of(UP, 58))),
            (
                "sendgrid-api-key",
                format!("SG.{}.{}", of(URL, 22), ends(URL, 43)),
            ),
            (
                "brevo-api-key",
                format!("xkeysib-{}-{}", of(HEX, 64), of(ALL, 16)),
            ),
            ("mailchimp-api-key", format!("{}-us21", of(HEX, 32))),
            ("twilio-api-key", format!("SK{}", of(HEX, 32))),
            (
                "telegram-bot-token",
                format!("1234567890:AA{}", of(URL, 33)),
            ),
            (
                "discord-webhook",
                format!(
                    "discord.com/api/webhooks/{}/{}",
                    of("1234567", 18),
                    of(URL, 68)
                ),
            ),
            ("azure-storage-key", format!("AccountKey={}==", of(ALL, 86))),
            ("azure-client-secret", format!("aB38Q~{}", of(ALL, 34))),
            ("alibaba-access-key-id", format!("LTAI{}", of(ALL, 20))),
            ("digitalocean-token", format!("dop_v1_{}", of(HEX, 64))),
            ("heroku-api-key", format!("HRKU-AA{}", of(URL, 58))),
            ("fly-io-token", format!("fm2_{}", of(ALL, 200))),
            (
                "cloudflare-origin-ca-key",
                format!("v1.0-{}-{}", of(HEX, 24), of(HEX, 146)),
            ),
            ("vault-token", format!("hvs.{}", of(URL, 95))),
            (
                "terraform-cloud-token",
                format!("{}.atlasv1.{}", of(ALL, 14), of(URL, 67)),
            ),
            ("pulumi-token", format!("pul-{}", of(HEX, 40))),
            ("doppler-token", format!("dp.st.prd.{}", of(ALL, 43))),
            ("databricks-token", format!("dapi{}", of(HEX, 32))),
            ("planetscale-token", format!("pscale_pw_{}", of(URL, 43))),
            (
                "grafana-token",
                format!("glsa_{}_{}", of(ALL, 32), of(HEX, 8)),
            ),
            ("sentry-token", format!("sntryu_{}", of(HEX, 64))),
            (
                "postman-api-key",
                format!("PMAK-{}-{}", of(HEX, 24), of(HEX, 34)),
            ),
            ("linear-api-key", format!("lin_api_{}", of(ALL, 40))),
            (
                "notion-token",
                format!("ntn_{}{}", of("1234567", 11), of(ALL, 35)),
            ),
            (
                "airtable-token",
                format!("pat{}.{}", of(ALL, 14), of(HEX, 64)),
            ),
            ("shopify-token", format!("shpat_{}", of(HEX, 32))),
            ("hugging-face-token", format!("hf_{}", of("aBcDeF", 34))),
            (
                "openai-api-key",
                format!("sk-proj-{}T3BlbkFJ{}", of(URL, 74), of(URL, 74)),
            ),
            ("sk-ant-api-key", format!("sk-ant-api03-{}AA", of(URL, 93))),
        ];
        for (rule, secret) in &given {
            for line in [secret.clone(), format!("KEY=\"{secret}\" # ours")] {
                let found = in_line(&line);
                let whole = format!("({} characters)", secret.chars().count());
                assert_eq!(found.len(), 1, "{rule}: {line}: {found:?}");
                assert_eq!(found[0].0, *rule, "{line}");
                assert!(found[0].1.ends_with(&whole), "{line}: {found:?}");
            }
            let (clean, _) = redact(&format!("KEY=\"{secret}\" # ours"));
            assert_eq!(clean, format!("KEY=\"[redacted: {rule}]\" # ours"));
        }
        for (rule, _, _) in RULES {
            let shown = given.iter().any(|(r, _)| *r == rule);
            assert!(shown || rule == "openssh-or-pem-private-key", "{rule}");
        }
        // What only looks like one.
        for text in [
            &*format!("sha256:{}", of(HEX, 64)),
            &*format!("integrity sha512-{}==", of(ALL, 86)),
            "npm_config_registry npm_lifecycle_event ghp_your_token_here glpat-xxxx",
            "https://hooks.slack.com/services/… sk-learn-contrib-with-a-very-long-name-indeed",
            &*format!("commit {}", of(HEX, 40)),
            "gl-dependency-scanning-report-of-this-project.json",
        ] {
            assert!(in_line(text).is_empty(), "{text}: {:?}", in_line(text));
        }
    }

    /// Two keys of the same start and length are two; a name with an accent or a space is
    /// said as it is, whatever the settings of Git.
    #[test]
    fn two_keys_of_the_same_look_in_the_history() {
        let dir = std::env::temp_dir().join(format!("runix-leaks-two-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        git(&["init", "--quiet"]);
        git(&["config", "diff.noprefix", "true"]);
        let other = format!("AKIA{}", "Z".repeat(16));
        let two = format!("A={}\nB={other}\nC={other}\n", aws());
        std::fs::write(dir.join("clés à moi.env"), &two).unwrap();
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", "oops"]);
        let found = in_history(&dir).unwrap();
        let said: Vec<_> = found.iter().map(|l| (&*l.file, l.line)).collect();
        assert_eq!(said, [("clés à moi.env", 1), ("clés à moi.env", 3)]);
        assert_eq!(in_tree(&dir).len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_tree_and_the_history_of_a_repository() {
        let dir = std::env::temp_dir().join(format!("runix-leaks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "--quiet"]);
        std::fs::write(dir.join("app.env"), format!("NAME=app\nKEY={}\n", aws())).unwrap();
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", "oops"]);
        let added = git(&["rev-parse", "HEAD"]);
        // Removed from the files: still in the history.
        std::fs::write(dir.join("app.env"), "NAME=app\n").unwrap();
        git(&["commit", "--quiet", "-am", "remove the key"]);
        assert!(in_tree(&dir).is_empty());
        let history = in_history(&dir).unwrap();
        assert_eq!(history.len(), 1, "{history:?}");
        assert_eq!(
            (
                history[0].file.as_str(),
                history[0].line,
                history[0].commit.as_deref()
            ),
            ("app.env", 2, Some(added.as_str()))
        );
        // An untracked file is a file of the project too.
        std::fs::write(dir.join("notes.txt"), format!("x\ny\n{}\n", aws())).unwrap();
        let tree = in_tree(&dir);
        assert_eq!(tree.len(), 1);
        assert_eq!((tree[0].file.as_str(), tree[0].line), ("notes.txt", 3));
    }
}
