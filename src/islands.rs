//! The interactive parts of the site. Each island renders on the server like any view
//! and, compiled to WebAssembly, hydrates in the browser from the same code.

use paquets::prelude::*;

use crate::i18n::{L, Lang};
use crate::icons::icon;
use crate::routes::{Page as PageKind, Route};

/// The repository of the project.
pub const REPO: &str = "https://github.com/maxlestage/RUNIX";

/// Every island, registered under the name used by [`island`].
pub const ISLANDS: [(&str, paquets::active::IslandFn); 4] = [
    ("menu", menu),
    ("pipeline", pipeline),
    ("terminal", terminal),
    ("workflow", workflow),
];

fn lang(props: &str) -> Lang {
    Lang::parse(props.split('|').next().unwrap_or("")).unwrap_or(Lang::En)
}

/// The name of a page in the menus.
pub fn page_label(page: PageKind) -> L {
    match page {
        PageKind::Home => L("Overview", "Présentation", "Presentación"),
        PageKind::Platform => L("Platform", "Plateforme", "Plataforma"),
        PageKind::Architecture => L("Architecture", "Architecture", "Arquitectura"),
        PageKind::Roadmap => L("Roadmap", "Feuille de route", "Hoja de ruta"),
        PageKind::NotFound => L("Not found", "Introuvable", "No encontrada"),
    }
}

fn page_key(page: PageKind) -> &'static str {
    match page {
        PageKind::Home => "home",
        PageKind::Platform => "platform",
        PageKind::Architecture => "architecture",
        PageKind::Roadmap => "roadmap",
        PageKind::NotFound => "404",
    }
}

/// The props of [`menu`]: the language and the page it is on.
pub fn menu_props(route: Route) -> String {
    format!("{}|{}", route.lang.code(), page_key(route.page))
}

// ----- Mobile menu --------------------------------------------------------------------

/// The burger button and the full-screen menu it opens (phones and tablets).
pub fn menu(props: &str) -> Node {
    let lang = lang(props);
    let current = props.split('|').nth(1).unwrap_or("").to_owned();
    let open = use_state(false);
    effect(move || {
        let _open = open.get();
        #[cfg(target_arch = "wasm32")]
        crate::client::lock_scroll(_open);
    });
    let label = L("Menu", "Menu", "Menú").get(lang);
    fragment([
        button()
            .class("burger")
            .class_if("is-open", move || open.get())
            .attr("type", "button")
            .attr("aria-label", label)
            .attr("aria-controls", "drawer")
            .attr_dyn("aria-expanded", move || open.get().to_string())
            .on_click(move |_| open.update(|o| *o = !*o))
            .child(span())
            .child(span())
            .child(span()),
        div()
            .id("drawer")
            .class("drawer")
            .class_if("is-open", move || open.get())
            .on("keydown", move |e| {
                if e.key() == "Escape" {
                    open.set(false);
                }
            })
            .child(
                nav()
                    .class("drawer__nav")
                    .attr("aria-label", label)
                    .children(PageKind::MAIN.iter().enumerate().map(|(i, &page)| {
                        let link = a()
                            .class("drawer__link")
                            .style(format!("--i:{i}"))
                            .href(Route::new(lang, page).href())
                            .on_click(move |_| open.set(false))
                            .child(span().class("drawer__num").text(format!("0{}", i + 1)))
                            .child(span().text(page_label(page).get(lang)))
                            .child(icon("arrow"));
                        if page_key(page) == current {
                            link.class("is-current").attr("aria-current", "page")
                        } else {
                            link
                        }
                    })),
            )
            .child(
                div()
                    .class("drawer__foot")
                    .style("--i:4")
                    .child(div().class("drawer__langs").children(Lang::ALL.map(|l| {
                        let page = PageKind::MAIN
                            .into_iter()
                            .find(|&p| page_key(p) == current)
                            .unwrap_or(PageKind::Home);
                        let link = a()
                            .href(Route::new(l, page).href())
                            .attr("hreflang", l.code())
                            .attr("lang", l.code())
                            .text(l.name());
                        if l == lang {
                            link.class("is-current").attr("aria-current", "true")
                        } else {
                            link
                        }
                    })))
                    .child(
                        a().class("btn btn--primary btn--block")
                            .href(REPO)
                            .attr("rel", "noopener")
                            .child(icon("github"))
                            .child(span().text("GitHub")),
                    ),
            ),
    ])
}

// ----- Pipeline simulator -------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Pending,
    Running,
    Success,
    Failed,
    Skipped,
    /// Waiting for a manual approval.
    Manual,
    /// Reused from the cache, without running.
    Cached,
}

impl Status {
    pub fn key(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Running => "running",
            Status::Success => "success",
            Status::Failed => "failed",
            Status::Skipped => "skipped",
            Status::Manual => "manual",
            Status::Cached => "cached",
        }
    }

    fn label(self) -> L {
        match self {
            Status::Pending => L("queued", "en attente", "en cola"),
            Status::Running => L("running", "en cours", "en curso"),
            Status::Success => L("passed", "réussi", "correcto"),
            Status::Failed => L("failed", "en échec", "fallido"),
            Status::Skipped => L("skipped", "ignoré", "omitido"),
            Status::Manual => L("approval", "approbation", "aprobación"),
            Status::Cached => L("cache hit", "cache hit", "cache hit"),
        }
    }

    fn done(self) -> bool {
        matches!(self, Status::Success | Status::Cached)
    }
}

/// A job of the demo pipeline.
pub struct JobDef {
    pub name: &'static str,
    pub runner: &'static str,
    pub stage: usize,
    pub deps: &'static [usize],
    /// Duration, in ticks of 100 ms.
    pub ticks: u32,
    /// Reused from the cache on the next run.
    pub cacheable: bool,
    /// Needs an approval before it runs.
    pub manual: bool,
}

const fn job(
    name: &'static str,
    runner: &'static str,
    stage: usize,
    deps: &'static [usize],
    ticks: u32,
) -> JobDef {
    JobDef {
        name,
        runner,
        stage,
        deps,
        ticks,
        cacheable: false,
        manual: false,
    }
}

pub const JOB_COUNT: usize = 10;
pub const STAGE_COUNT: usize = 6;

/// The job that fails when a failure is injected.
pub const FAIL_JOB: usize = 5;

pub const JOBS: [JobDef; JOB_COUNT] = [
    job("checkout", "linux-x64", 0, &[], 6),
    JobDef {
        cacheable: true,
        ..job("fmt", "linux-x64", 1, &[0], 8)
    },
    JobDef {
        cacheable: true,
        ..job("clippy", "linux-x64", 1, &[0], 14)
    },
    JobDef {
        cacheable: true,
        ..job("audit", "linux-arm64", 1, &[0], 11)
    },
    job("test · linux", "linux-x64", 2, &[1, 2], 20),
    job("test · macos", "macos-arm64", 2, &[1, 2], 26),
    job("test · windows", "windows-x64", 2, &[1, 2], 30),
    job("build", "linux-x64", 3, &[4, 5, 6], 18),
    job("sbom + sign", "linux-arm64", 4, &[3, 7], 10),
    JobDef {
        manual: true,
        ..job("deploy", "prod-eu", 5, &[8], 14)
    },
];

/// The state of the whole pipeline.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Overall {
    Idle,
    Running,
    Waiting,
    Failed,
    Success,
}

/// A line of the live log: time (ticks), kind (`run`, `ok`, `err`, `info`), text.
pub type Log = (u32, &'static str, String);

/// The demo pipeline: a small, deterministic scheduler over [`JOBS`].
#[derive(Clone, PartialEq, Debug)]
pub struct Sim {
    pub status: [Status; JOB_COUNT],
    /// Ticks spent running, per job.
    pub spent: [u32; JOB_COUNT],
    pub clock: u32,
    /// The scheduler still has something to do without a human.
    pub active: bool,
    pub started: bool,
    /// Completed runs: the next one reuses the cache.
    pub runs: u32,
    pub inject: bool,
    retried: bool,
}

impl Default for Sim {
    fn default() -> Self {
        Sim::new()
    }
}

impl Sim {
    pub fn new() -> Sim {
        Sim {
            status: [Status::Pending; JOB_COUNT],
            spent: [0; JOB_COUNT],
            clock: 0,
            active: false,
            started: false,
            runs: 0,
            inject: false,
            retried: false,
        }
    }

    /// Queues a new run (keeps the cache of the previous one).
    pub fn start(&mut self) -> Vec<Log> {
        self.status = [Status::Pending; JOB_COUNT];
        self.spent = [0; JOB_COUNT];
        self.clock = 0;
        self.active = true;
        self.started = true;
        self.retried = false;
        vec![(
            0,
            "info",
            format!(
                "pipeline #{} queued · trigger: push → main",
                1042 + self.runs
            ),
        )]
    }

    /// One tick of 100 ms.
    pub fn step(&mut self) -> Vec<Log> {
        let mut logs = Vec::new();
        if !self.active {
            return logs;
        }
        self.clock += 1;
        for (i, def) in JOBS.iter().enumerate() {
            match self.status[i] {
                Status::Pending => {
                    let deps = def.deps.iter().map(|&d| self.status[d]);
                    if deps
                        .clone()
                        .any(|s| matches!(s, Status::Failed | Status::Skipped))
                    {
                        self.status[i] = Status::Skipped;
                        logs.push((self.clock, "info", format!("{} skipped", def.name)));
                    } else if deps.clone().all(Status::done) {
                        if def.manual {
                            self.status[i] = Status::Manual;
                            logs.push((
                                self.clock,
                                "info",
                                format!("{} is waiting for a manual approval", def.name),
                            ));
                        } else if def.cacheable && self.runs > 0 {
                            self.status[i] = Status::Cached;
                            logs.push((
                                self.clock,
                                "ok",
                                format!("{} reused · cache hit: inputs unchanged", def.name),
                            ));
                        } else {
                            self.status[i] = Status::Running;
                            logs.push((
                                self.clock,
                                "run",
                                format!("{} started on {}", def.name, def.runner),
                            ));
                        }
                    }
                }
                Status::Running => {
                    self.spent[i] += 1;
                    if self.spent[i] >= def.ticks {
                        if self.inject && i == FAIL_JOB && !self.retried {
                            self.status[i] = Status::Failed;
                            logs.push((
                                self.clock,
                                "err",
                                format!("{} failed · exit code 101 (1 test failed)", def.name),
                            ));
                        } else {
                            self.status[i] = Status::Success;
                            logs.push((
                                self.clock,
                                "ok",
                                format!("{} passed in {}", def.name, seconds(self.spent[i])),
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
        let busy = self
            .status
            .iter()
            .any(|s| matches!(s, Status::Pending | Status::Running));
        if !busy {
            self.active = false;
            match self.overall() {
                Overall::Success => {
                    self.runs += 1;
                    logs.push((
                        self.clock,
                        "ok",
                        format!("pipeline succeeded in {}", seconds(self.clock)),
                    ));
                }
                Overall::Failed => logs.push((
                    self.clock,
                    "err",
                    "pipeline failed · retry the failed job to resume".to_owned(),
                )),
                _ => {}
            }
        }
        logs
    }

    /// Runs the failed job again; the jobs it blocked are queued again.
    pub fn retry(&mut self) -> Vec<Log> {
        let mut logs = Vec::new();
        for (i, def) in JOBS.iter().enumerate() {
            match self.status[i] {
                Status::Failed => {
                    self.status[i] = Status::Running;
                    self.spent[i] = 0;
                    logs.push((
                        self.clock,
                        "run",
                        format!("{} retried on {} (attempt 2)", def.name, def.runner),
                    ));
                }
                Status::Skipped => self.status[i] = Status::Pending,
                _ => {}
            }
        }
        if !logs.is_empty() {
            self.retried = true;
            self.active = true;
        }
        logs
    }

    /// Approves the manual job.
    pub fn approve(&mut self) -> Vec<Log> {
        let mut logs = Vec::new();
        for (i, def) in JOBS.iter().enumerate() {
            if self.status[i] == Status::Manual {
                self.status[i] = Status::Running;
                self.active = true;
                logs.push((
                    self.clock,
                    "run",
                    format!("{} approved · canary rollout on {}", def.name, def.runner),
                ));
            }
        }
        logs
    }

    pub fn overall(&self) -> Overall {
        let has = |s: Status| self.status.contains(&s);
        if !self.started {
            Overall::Idle
        } else if has(Status::Running) || (has(Status::Pending) && self.active) {
            Overall::Running
        } else if has(Status::Failed) {
            Overall::Failed
        } else if has(Status::Manual) {
            Overall::Waiting
        } else if self.status.iter().all(|s| s.done()) {
            Overall::Success
        } else {
            Overall::Running
        }
    }

    pub fn finished(&self) -> usize {
        self.status.iter().filter(|s| s.done()).count()
    }

    /// Progress of a job, in percent.
    pub fn progress(&self, i: usize) -> u32 {
        match self.status[i] {
            Status::Success | Status::Cached => 100,
            Status::Running | Status::Failed => (self.spent[i] * 100 / JOBS[i].ticks).min(100),
            _ => 0,
        }
    }

    /// Every job of the stage is done.
    pub fn stage_done(&self, stage: usize) -> bool {
        JOBS.iter()
            .enumerate()
            .filter(|(_, def)| def.stage == stage)
            .all(|(i, _)| self.status[i].done())
    }
}

/// `12` ticks → `1.2s`.
pub fn seconds(ticks: u32) -> String {
    format!("{}.{}s", ticks / 10, ticks % 10)
}

/// Applies a change to the simulation and appends what it logged.
fn act(sim: State<Sim>, logs: State<Vec<Log>>, f: impl FnOnce(&mut Sim) -> Vec<Log>) {
    let mut new = Vec::new();
    sim.update(|s| new = f(s));
    push_logs(logs, new);
    #[cfg(target_arch = "wasm32")]
    crate::client::sim::run(sim, logs);
}

/// Appends lines to the log, which keeps the last ones.
pub fn push_logs(logs: State<Vec<Log>>, new: Vec<Log>) {
    if new.is_empty() {
        return;
    }
    logs.update(|l| {
        l.extend(new);
        let extra = l.len().saturating_sub(40);
        l.drain(..extra);
    });
}

/// A live pipeline: a DAG of ten jobs scheduled in the browser, with parallel jobs, a
/// cache, a failure to inject and retry, and a manual approval before the deployment.
pub fn pipeline(props: &str) -> Node {
    let lang = lang(props);
    let sim = use_state(Sim::new());
    let logs = use_state(Vec::<Log>::new());
    let t = move |l: L| l.get(lang);

    let overall = move || sim.with(Sim::overall);
    let stages = (0..STAGE_COUNT).map(|stage| {
        let jobs = JOBS
            .iter()
            .enumerate()
            .filter(move |(_, def)| def.stage == stage)
            .map(move |(i, def)| {
                div()
                    .class("job")
                    .attr_dyn("data-status", move || {
                        sim.with(|s| s.status[i].key()).to_owned()
                    })
                    .style_dyn("--p", move || format!("{}%", sim.with(|s| s.progress(i))))
                    .child(span().class("job__state").attr("aria-hidden", "true"))
                    .child(
                        span()
                            .class("job__text")
                            .child(strong().text(def.name))
                            .child(small().text_dyn(move || {
                                let (status, spent) = sim.with(|s| (s.status[i], s.spent[i]));
                                match status {
                                    Status::Running | Status::Success | Status::Failed => {
                                        format!("{} · {}", status.label().get(lang), seconds(spent))
                                    }
                                    _ => status.label().get(lang).to_owned(),
                                }
                            })),
                    )
                    .child(span().class("job__bar").attr("aria-hidden", "true"))
            });
        div()
            .class("stage")
            .class_if("is-done", move || sim.with(|s| s.stage_done(stage)))
            .child(span().class("stage__num").text(format!("0{}", stage + 1)))
            .child(div().class("stage__jobs").children(jobs))
    });

    div()
        .class("sim")
        .attr_dyn("data-state", move || {
            match overall() {
                Overall::Idle => "idle",
                Overall::Running => "running",
                Overall::Waiting => "waiting",
                Overall::Failed => "failed",
                Overall::Success => "success",
            }
            .to_owned()
        })
        .on_mount(move |_el| {
            #[cfg(target_arch = "wasm32")]
            crate::client::sim::autostart(_el, sim, logs);
        })
        .child(
            div()
                .class("sim__bar")
                .child(span().class("sim__led").attr("aria-hidden", "true"))
                .child(strong().text_dyn(move || {
                    format!("pipeline #{}", 1042 + sim.with(|s| s.runs.min(9999)))
                }))
                .child(span().class("sim__branch").text("main"))
                .child(span().class("sim__status").text_dyn(move || {
                    match overall() {
                        Overall::Idle => t(L("ready", "prêt", "listo")),
                        Overall::Running => t(L("running", "en cours", "en curso")),
                        Overall::Waiting => t(L(
                            "waiting for approval",
                            "en attente d'approbation",
                            "esperando aprobación",
                        )),
                        Overall::Failed => t(L("failed", "en échec", "fallido")),
                        Overall::Success => t(L("succeeded", "réussi", "correcto")),
                    }
                    .to_owned()
                }))
                .child(span().class("sim__time").text_dyn(move || {
                    let (clock, done) = sim.with(|s| (s.clock, s.finished()));
                    format!("{} · {done}/{JOB_COUNT}", seconds(clock))
                })),
        )
        .child(div().class("sim__stages").children(stages))
        .child(
            div()
                .class("sim__controls")
                .child(
                    button()
                        .class("btn btn--primary btn--sm")
                        .attr("type", "button")
                        .bool_attr("disabled", move || overall() == Overall::Running)
                        .on_click(move |_| act(sim, logs, Sim::start))
                        .child(icon("play"))
                        .child(span().text_dyn(move || {
                            if sim.with(|s| s.started) {
                                t(L("Run again", "Relancer", "Ejecutar de nuevo"))
                            } else {
                                t(L("Run pipeline", "Lancer le pipeline", "Ejecutar pipeline"))
                            }
                            .to_owned()
                        })),
                )
                .child(
                    button()
                        .class("btn btn--ghost btn--sm btn--toggle")
                        .attr("type", "button")
                        .attr_dyn("aria-pressed", move || sim.with(|s| s.inject).to_string())
                        .on_click(move |_| sim.update(|s| s.inject = !s.inject))
                        .child(icon("bug"))
                        .child(span().text(t(L(
                            "Inject a failure",
                            "Injecter un échec",
                            "Inyectar un fallo",
                        )))),
                )
                .child(
                    button()
                        .class("btn btn--warn btn--sm")
                        .attr("type", "button")
                        .bool_attr("hidden", move || overall() != Overall::Failed)
                        .on_click(move |_| act(sim, logs, Sim::retry))
                        .child(icon("retry"))
                        .child(span().text(t(L(
                            "Retry failed job",
                            "Relancer le job en échec",
                            "Reintentar el job fallido",
                        )))),
                )
                .child(
                    button()
                        .class("btn btn--warn btn--sm")
                        .attr("type", "button")
                        .bool_attr("hidden", move || overall() != Overall::Waiting)
                        .on_click(move |_| act(sim, logs, Sim::approve))
                        .child(icon("check"))
                        .child(span().text(t(L(
                            "Approve deployment",
                            "Approuver le déploiement",
                            "Aprobar el despliegue",
                        )))),
                ),
        )
        .child(
            div()
                .class("sim__logs")
                .attr("role", "log")
                .attr(
                    "aria-label",
                    t(L("Live logs", "Logs en direct", "Logs en directo")),
                )
                .children_dyn(move || {
                    let lines =
                        logs.with(|l| l.iter().rev().take(7).rev().cloned().collect::<Vec<Log>>());
                    if lines.is_empty() {
                        return vec![
                            p().attr("data-kind", "info")
                                .child(span().text("0.0s"))
                                .child(span().text("$ runix pipeline run --watch"))
                                .into(),
                        ];
                    }
                    lines
                        .into_iter()
                        .map(|(clock, kind, text)| {
                            p().attr("data-kind", kind)
                                .child(span().text(seconds(clock)))
                                .child(span().text(text))
                                .into()
                        })
                        .collect()
                }),
        )
        .into()
}

// ----- Typing terminal ----------------------------------------------------------------

/// The session typed by the terminal: commands (typed) and their output (printed).
pub const SESSION: [(bool, &str); 14] = [
    (true, "runix init"),
    (false, "✓ created .runix/pipeline.yml"),
    (true, "runix validate"),
    (false, "✓ workflow valid · 10 jobs · 6 stages · DAG acyclic"),
    (true, "runix pipeline run --watch"),
    (
        false,
        "▸ #1042 queued → scheduler picked linux-arm64-07 (warm cache)",
    ),
    (false, "✓ fmt   ✓ clippy   ✓ audit   ✓ test ×3   ✓ build"),
    (false, "✓ pipeline succeeded · sbom + signature attached"),
    (true, "runix cache inspect"),
    (false, "✓ 3 tasks reused · inputs unchanged · key 9f2c41…"),
    (true, "runix deploy --env production --strategy canary"),
    (false, "▸ waiting for approval (security-admin)…"),
    (false, "✓ canary 10% → 50% → 100% · health checks green"),
    (true, "runix doctor"),
];

/// Ticks a line takes: one per typed character, a pause for printed lines.
fn line_ticks(typed: bool, text: &str) -> usize {
    if typed { text.chars().count() + 8 } else { 6 }
}

/// Ticks of the whole session.
pub fn session_ticks() -> usize {
    SESSION
        .iter()
        .map(|(typed, text)| line_ticks(*typed, text))
        .sum()
}

/// What line `index` shows at `tick`: `None` before its turn.
pub fn line_at(index: usize, tick: usize) -> Option<String> {
    let before: usize = SESSION[..index]
        .iter()
        .map(|(typed, text)| line_ticks(*typed, text))
        .sum();
    if tick < before {
        return None;
    }
    let (typed, text) = SESSION[index];
    if typed {
        Some(text.chars().take(tick - before).collect())
    } else {
        Some(text.to_owned())
    }
}

/// A terminal that types a RUNIX session, in a loop, when it scrolls into view.
pub fn terminal(props: &str) -> Node {
    let lang = lang(props);
    // The server renders the whole session (readable without WebAssembly).
    let tick = use_state(session_ticks());
    div()
        .class("term")
        .attr("role", "img")
        .attr(
            "aria-label",
            L(
                "A terminal session with the runix command line tool",
                "Une session de terminal avec la commande runix",
                "Una sesión de terminal con el comando runix",
            )
            .get(lang),
        )
        .on_mount(move |_el| {
            #[cfg(target_arch = "wasm32")]
            crate::client::terminal::start(_el, tick);
        })
        .child(
            div()
                .class("term__bar")
                .child(span())
                .child(span())
                .child(span())
                .child(em().text("runix — zsh")),
        )
        .child(
            div()
                .class("term__body")
                .attr("aria-hidden", "true")
                .children(SESSION.iter().enumerate().map(|(i, (typed, full))| {
                    // The whole line, invisible, keeps the room the typed text will
                    // take: nothing moves below the terminal while it types.
                    p().class(if *typed { "term__cmd" } else { "term__out" })
                        .class_if("is-typing", move || {
                            let now = tick.get();
                            line_at(i, now).is_some()
                                && (i + 1 == SESSION.len() || line_at(i + 1, now).is_none())
                        })
                        .child(span().class("term__ghost").text(*full))
                        .child(
                            span()
                                .class("term__live")
                                .bool_attr("hidden", move || line_at(i, tick.get()).is_none())
                                .text_dyn(move || line_at(i, tick.get()).unwrap_or_default()),
                        )
                })),
        )
        .into()
}

// ----- Workflow samples ---------------------------------------------------------------

/// The workflow files shown by [`workflow`]: file name and source.
pub const WORKFLOWS: [(&str, &str); 3] = [
    (
        "pipeline.yml",
        r#"version: 1
project: my-project
pipeline:
  name: main
  trigger:
    push:
      branches: [main]
    pull_request: true
  concurrency:
    group: main
    limit: 4
  jobs:
    lint:
      runner: linux
      steps:
        - run: cargo fmt --check
        - run: cargo clippy -- -D warnings
    tests:
      runner: linux
      depends_on: [lint]
      steps:
        - run: cargo test --all
    release:
      runner: linux
      depends_on: [tests]
      if: branch == "main"
      steps:
        - run: cargo build --release
        - artifact:
            upload: target/release
            name: release-build"#,
    ),
    (
        "matrix.yml",
        r#"jobs:
  test:
    matrix:
      os: [linux, macos, windows]
      rust: [stable, beta]
    runner:
      os: "${{ matrix.os }}"
    steps:
      - run: cargo test"#,
    ),
    (
        "resources.yml",
        r#"jobs:
  build:
    runner: linux
    resources:
      cpu: 4
      memory: 8GB
      disk: 20GB
      timeout: 30m
      network: restricted
    retry:
      max: 2
      on: [runner_lost, timeout]"#,
    ),
];

/// The highlighted source of a workflow: rendered by the server only (hydration never
/// touches raw HTML, so the browser bundle does not carry the highlighter).
fn workflow_html(index: usize) -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::server::yaml::highlight(WORKFLOWS[index].1)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = index;
        String::new()
    }
}

/// Workflow files behind tabs.
pub fn workflow(props: &str) -> Node {
    let lang = lang(props);
    let tab = use_state(0usize);
    let count = WORKFLOWS.len();
    div()
        .class("window")
        .child(
            div().class("window__bar").child(
                div()
                    .class("tabs")
                    .attr("role", "tablist")
                    .attr(
                        "aria-label",
                        L(
                            "Workflow files",
                            "Fichiers de workflow",
                            "Archivos de workflow",
                        )
                        .get(lang),
                    )
                    .attr_dyn("style", move || {
                        format!("--tab:{};--tabs:{count}", tab.get())
                    })
                    .child(span().class("tabs__pill").attr("aria-hidden", "true"))
                    .children(WORKFLOWS.iter().enumerate().map(|(i, (file, _))| {
                        button()
                            .class("tabs__tab")
                            .class_if("is-active", move || tab.get() == i)
                            .attr("type", "button")
                            .attr("role", "tab")
                            .attr_dyn("aria-selected", move || (tab.get() == i).to_string())
                            .on_click(move |_| tab.set(i))
                            .text(*file)
                    })),
            ),
        )
        .children((0..count).map(|i| {
            div()
                .class("window__panel")
                .attr("role", "tabpanel")
                .bool_attr("hidden", move || tab.get() != i)
                .child(pre().class("code").child(code().html(workflow_html(i))))
        }))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(sim: &mut Sim) -> Vec<Log> {
        let mut logs = Vec::new();
        for _ in 0..2000 {
            if !sim.active {
                break;
            }
            logs.extend(sim.step());
        }
        logs
    }

    #[test]
    fn a_run_stops_at_the_approval_then_succeeds() {
        let mut sim = Sim::new();
        assert_eq!(sim.overall(), Overall::Idle);
        sim.start();
        run(&mut sim);
        assert_eq!(sim.overall(), Overall::Waiting);
        assert_eq!(sim.finished(), JOB_COUNT - 1);
        // Jobs of a stage ran in parallel: the run is shorter than the sum of its jobs.
        let sum: u32 = JOBS.iter().map(|j| j.ticks).sum();
        assert!(sim.clock < sum);
        assert!(!sim.approve().is_empty());
        run(&mut sim);
        assert_eq!(sim.overall(), Overall::Success);
        assert_eq!(sim.runs, 1);
    }

    #[test]
    fn the_second_run_reuses_the_cache() {
        let mut sim = Sim::new();
        sim.start();
        run(&mut sim);
        sim.approve();
        run(&mut sim);
        let first = sim.clock;
        sim.start();
        run(&mut sim);
        assert_eq!(
            sim.status.iter().filter(|&&s| s == Status::Cached).count(),
            3
        );
        sim.approve();
        run(&mut sim);
        assert_eq!(sim.overall(), Overall::Success);
        assert!(sim.clock < first);
    }

    #[test]
    fn a_failure_blocks_what_depends_on_it_until_the_retry() {
        let mut sim = Sim::new();
        sim.inject = true;
        sim.start();
        run(&mut sim);
        assert_eq!(sim.overall(), Overall::Failed);
        assert_eq!(sim.status[FAIL_JOB], Status::Failed);
        assert_eq!(sim.status[7], Status::Skipped);
        assert_eq!(sim.status[9], Status::Skipped);
        // A skipped job never counts as passed.
        assert!(sim.finished() < JOB_COUNT - 3);
        assert!(!sim.retry().is_empty());
        run(&mut sim);
        assert_eq!(sim.overall(), Overall::Waiting);
        sim.approve();
        run(&mut sim);
        assert_eq!(sim.overall(), Overall::Success);
    }

    #[test]
    fn jobs_only_depend_on_earlier_stages() {
        for def in &JOBS {
            assert!(def.stage < STAGE_COUNT);
            for &dep in def.deps {
                assert!(JOBS[dep].stage < def.stage, "{}", def.name);
            }
        }
    }

    #[test]
    fn the_terminal_types_line_after_line() {
        assert_eq!(line_at(0, 0).as_deref(), Some(""));
        assert_eq!(line_at(0, 5).as_deref(), Some("runix"));
        assert_eq!(line_at(1, 5), None);
        let total = session_ticks();
        for (i, (_, text)) in SESSION.iter().enumerate() {
            assert_eq!(line_at(i, total).as_deref(), Some(*text));
        }
    }
}
