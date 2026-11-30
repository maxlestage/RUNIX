//! The interactive parts of the site. Each island renders on the server like any view
//! and, compiled to WebAssembly, hydrates in the browser from the same code.

use paquets::prelude::*;

use crate::i18n::{L, Lang};
use crate::icons::icon;
use crate::routes::{Page as PageKind, Route};

/// The repository of the project.
pub const REPO: &str = "https://github.com/maxlestage/RUNIX";

/// Every island, registered under the name used by [`island`].
pub const ISLANDS: [(&str, paquets::active::IslandFn); 6] = [
    ("apple", apple),
    ("lab", lab),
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
        PageKind::Lab => L("Lab", "Lab", "Lab"),
        PageKind::Apple => L("Apple", "Apple", "Apple"),
        PageKind::Architecture => L("Architecture", "Architecture", "Arquitectura"),
        PageKind::Roadmap => L("Roadmap", "Feuille de route", "Hoja de ruta"),
        PageKind::NotFound => L("Not found", "Introuvable", "No encontrada"),
    }
}

fn page_key(page: PageKind) -> &'static str {
    match page {
        PageKind::Home => "home",
        PageKind::Platform => "platform",
        PageKind::Lab => "lab",
        PageKind::Apple => "apple",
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
                    .style("--i:6")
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

// ----- RUNIX LAB: a simulated fleet -----------------------------------------------------

/// The pools of the lab. Linux machines are real containers; the others are simulated.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fleet {
    Linux,
    Mac,
    Arm,
    MacIntel,
}

impl Fleet {
    fn prefix(self) -> &'static str {
        match self {
            Fleet::Linux => "linux",
            Fleet::Mac => "macos",
            Fleet::Arm => "arm64",
            Fleet::MacIntel => "macintel",
        }
    }

    /// Jobs really run there (a Docker container), instead of being simulated.
    pub fn real(self) -> bool {
        self == Fleet::Linux
    }

    /// A job asking for `target` can be placed on a machine of this pool.
    pub fn runs(self, target: Fleet) -> bool {
        self == target || (target == Fleet::Mac && self == Fleet::MacIntel)
    }
}

/// Machines the lab can show.
pub const LAB_SLOTS: usize = 16;

/// The machines of the lab, in the order they join it when it scales up.
pub const LAB_MACHINES: [(Fleet, u8); LAB_SLOTS] = [
    (Fleet::Linux, 1),
    (Fleet::Mac, 1),
    (Fleet::Linux, 2),
    (Fleet::Linux, 3),
    (Fleet::Mac, 2),
    (Fleet::Arm, 1),
    (Fleet::Linux, 4),
    (Fleet::MacIntel, 1),
    (Fleet::Linux, 5),
    (Fleet::Linux, 6),
    (Fleet::Mac, 3),
    (Fleet::Linux, 7),
    (Fleet::Arm, 2),
    (Fleet::Mac, 4),
    (Fleet::Linux, 8),
    (Fleet::MacIntel, 2),
];

/// The sizes of the demo: name of the mode, machines.
pub const LAB_SIZES: [(&str, usize); 3] = [("Tiny", 2), ("Developer", 8), ("Standard", 16)];

/// `linux-03`, `macos-01`…
pub fn machine_name(index: usize) -> String {
    let (fleet, number) = LAB_MACHINES[index];
    format!("{}-{number:02}", fleet.prefix())
}

/// A job waiting for, or running on, a machine of the lab.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LabJob {
    pub id: u32,
    pub target: Fleet,
    /// Duration, in ticks of 100 ms.
    pub ticks: u32,
}

impl LabJob {
    fn command(&self) -> &'static str {
        match self.target {
            Fleet::Linux => "cargo test",
            Fleet::Mac | Fleet::MacIntel => "swift test",
            Fleet::Arm => "cargo build",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MachineState {
    Idle,
    Busy { job: LabJob, left: u32 },
    Offline { left: u32 },
}

/// The lab: a queue, a scheduler and a fleet of real and simulated machines, with
/// faults to inject. Deterministic: the same clicks give the same run.
#[derive(Clone, PartialEq, Debug)]
pub struct Lab {
    /// Machines in the lab (the first ones of [`LAB_MACHINES`]).
    pub size: usize,
    pub machines: [MachineState; LAB_SLOTS],
    pub queue: Vec<LabJob>,
    pub clock: u32,
    /// Jobs finished on real machines, and on simulated ones: never added up.
    pub done_real: u32,
    pub done_simulated: u32,
    /// Jobs put back in the queue after their machine was lost.
    pub requeued: u32,
    /// Ticks of network latency left.
    pub latency: u32,
    next_id: u32,
    seed: u32,
    cursor: usize,
}

impl Default for Lab {
    fn default() -> Self {
        Lab::new()
    }
}

impl Lab {
    pub fn new() -> Lab {
        Lab {
            size: 8,
            machines: [MachineState::Idle; LAB_SLOTS],
            queue: Vec::new(),
            clock: 0,
            done_real: 0,
            done_simulated: 0,
            requeued: 0,
            latency: 0,
            next_id: 1,
            seed: 0x2545_f491,
            cursor: 0,
        }
    }

    fn random(&mut self, below: u32) -> u32 {
        self.seed = self
            .seed
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        (self.seed >> 16) % below.max(1)
    }

    pub fn busy(&self) -> usize {
        self.machines[..self.size]
            .iter()
            .filter(|m| matches!(m, MachineState::Busy { .. }))
            .count()
    }

    /// Progress of the job of a machine, in percent.
    pub fn progress(&self, index: usize) -> u32 {
        match self.machines[index] {
            MachineState::Busy { job, left } => 100 - left * 100 / job.ticks.max(1),
            _ => 0,
        }
    }

    /// Changes the number of machines; the jobs of those that leave go back to the queue.
    pub fn scale(&mut self, size: usize) -> Vec<Log> {
        let size = size.clamp(1, LAB_SLOTS);
        for index in size..LAB_SLOTS {
            if let MachineState::Busy { job, .. } = self.machines[index] {
                self.queue.insert(0, job);
                self.requeued += 1;
            }
            self.machines[index] = MachineState::Idle;
        }
        self.size = size;
        // A job no machine of the lab can run would wait for ever.
        let fleets: Vec<Fleet> = LAB_MACHINES[..size].iter().map(|m| m.0).collect();
        self.queue
            .retain(|job| fleets.iter().any(|fleet| fleet.runs(job.target)));
        let mode = LAB_SIZES
            .iter()
            .find(|(_, machines)| *machines == size)
            .map_or("custom", |(name, _)| name);
        vec![(
            self.clock,
            "info",
            format!(
                "$ runix lab start --mode {} · {size} machines",
                mode.to_lowercase()
            ),
        )]
    }

    /// One tick of 100 ms: machines work, a job may arrive, the scheduler places.
    pub fn step(&mut self) -> Vec<Log> {
        let mut logs = Vec::new();
        self.clock += 1;
        if self.latency > 0 {
            self.latency -= 1;
            if self.latency == 0 {
                logs.push((
                    self.clock,
                    "ok",
                    "network latency back to normal".to_owned(),
                ));
            }
        }
        // With latency, everything takes twice as long.
        let slowed = self.latency > 0 && self.clock.is_multiple_of(2);
        for index in 0..self.size {
            match self.machines[index] {
                MachineState::Offline { left } if left <= 1 => {
                    self.machines[index] = MachineState::Idle;
                    logs.push((
                        self.clock,
                        "ok",
                        format!("{} is back online", machine_name(index)),
                    ));
                }
                MachineState::Offline { left } => {
                    self.machines[index] = MachineState::Offline { left: left - 1 };
                }
                MachineState::Busy { left, .. } if !slowed && left <= 1 => {
                    self.machines[index] = MachineState::Idle;
                    if LAB_MACHINES[index].0.real() {
                        self.done_real += 1;
                    } else {
                        self.done_simulated += 1;
                    }
                }
                MachineState::Busy { job, left } if !slowed => {
                    self.machines[index] = MachineState::Busy {
                        job,
                        left: left - 1,
                    };
                }
                _ => {}
            }
        }
        // Jobs arrive at a pace the lab can follow, whatever its size.
        let every = match self.size {
            0..=3 => 20,
            4..=11 => 5,
            _ => 3,
        };
        if self.clock % every == 1 && self.queue.len() < 8 {
            let machine = self.random(self.size as u32) as usize;
            let target = match LAB_MACHINES[machine].0 {
                Fleet::MacIntel => Fleet::Mac,
                fleet => fleet,
            };
            let ticks = 18 + self.random(24);
            self.queue.push(LabJob {
                id: self.next_id,
                target,
                ticks,
            });
            self.next_id += 1;
        }
        self.schedule(&mut logs);
        logs
    }

    /// Places every job that has a compatible, idle machine.
    fn schedule(&mut self, logs: &mut Vec<Log>) {
        let mut waiting = Vec::new();
        for job in std::mem::take(&mut self.queue) {
            let place = (0..self.size)
                .map(|k| (self.cursor + k) % self.size)
                .find(|&i| {
                    self.machines[i] == MachineState::Idle && LAB_MACHINES[i].0.runs(job.target)
                });
            match place {
                Some(index) => {
                    self.machines[index] = MachineState::Busy {
                        job,
                        left: job.ticks,
                    };
                    self.cursor = (index + 1) % self.size;
                    let real = LAB_MACHINES[index].0.real();
                    logs.push((
                        self.clock,
                        if real { "run" } else { "sim" },
                        format!(
                            "#{} {} → {} · {}",
                            job.id,
                            job.command(),
                            machine_name(index),
                            if real { "real" } else { "simulated" }
                        ),
                    ));
                }
                None => waiting.push(job),
            }
        }
        self.queue = waiting;
    }

    /// Takes a machine offline (a busy one first): its job goes back to the queue.
    pub fn fault_offline(&mut self) -> Vec<Log> {
        let order = || (0..self.size).map(|k| (self.cursor + k) % self.size);
        let pick = order()
            .find(|&i| matches!(self.machines[i], MachineState::Busy { .. }))
            .or_else(|| order().find(|&i| self.machines[i] == MachineState::Idle));
        let Some(index) = pick else {
            return Vec::new();
        };
        let name = machine_name(index);
        let mut logs = vec![(
            self.clock,
            "info",
            format!("$ runix lab fault machine offline {name}"),
        )];
        if let MachineState::Busy { job, .. } = self.machines[index] {
            self.queue.insert(0, job);
            self.requeued += 1;
            logs.push((
                self.clock,
                "err",
                format!("{name} lost · job #{} goes back to the queue", job.id),
            ));
        }
        self.machines[index] = MachineState::Offline { left: 60 };
        self.cursor = (index + 1) % self.size;
        logs
    }

    /// Slows the network down for a while.
    pub fn fault_latency(&mut self) -> Vec<Log> {
        self.latency = 80;
        vec![(
            self.clock,
            "err",
            "$ runix lab fault network latency --duration 8s".to_owned(),
        )]
    }

    /// Clears every fault.
    pub fn clear(&mut self) -> Vec<Log> {
        for machine in &mut self.machines {
            if matches!(machine, MachineState::Offline { .. }) {
                *machine = MachineState::Idle;
            }
        }
        self.latency = 0;
        vec![(self.clock, "ok", "$ runix lab fault clear".to_owned())]
    }

    pub fn faulty(&self) -> bool {
        self.latency > 0
            || self.machines[..self.size]
                .iter()
                .any(|m| matches!(m, MachineState::Offline { .. }))
    }
}

/// Applies a change to the lab and appends what it logged.
fn lab_act(lab: State<Lab>, logs: State<Vec<Log>>, f: impl FnOnce(&mut Lab) -> Vec<Log>) {
    let mut new = Vec::new();
    lab.update(|l| new = f(l));
    push_logs(logs, new);
}

/// RUNIX LAB in the browser: a fleet of real and simulated machines, a queue and the
/// scheduler that places jobs, with machines to lose and a network to slow down.
pub fn lab(props: &str) -> Node {
    let lang = lang(props);
    let lab = use_state(Lab::new());
    let logs = use_state(Vec::<Log>::new());
    let t = move |l: L| l.get(lang);
    let real = t(L("REAL", "RÉEL", "REAL"));

    let counter = move |label: &'static str, class: &'static str, value: fn(&Lab) -> u32| {
        div()
            .class("lab__stat")
            .class(class)
            .child(strong().text_dyn(move || lab.with(value).to_string()))
            .child(span().text(label))
    };
    let machines = (0..LAB_SLOTS).map(|index| {
        let (fleet, _) = LAB_MACHINES[index];
        div()
            .class("machine")
            .attr("data-real", if fleet.real() { "true" } else { "false" })
            .attr_dyn("data-state", move || {
                match lab.with(|l| l.machines[index]) {
                    MachineState::Idle => "idle",
                    MachineState::Busy { .. } => "busy",
                    MachineState::Offline { .. } => "offline",
                }
                .to_owned()
            })
            .bool_attr("hidden", move || lab.with(|l| index >= l.size))
            .style_dyn("--p", move || {
                format!("{}%", lab.with(|l| l.progress(index)))
            })
            .child(
                span()
                    .class("machine__kind")
                    .text(if fleet.real() { real } else { "SIM" }),
            )
            .child(strong().text(machine_name(index)))
            .child(
                small().text_dyn(move || match lab.with(|l| l.machines[index]) {
                    MachineState::Idle => t(L("idle", "libre", "libre")).to_owned(),
                    MachineState::Busy { job, .. } => format!("#{} {}", job.id, job.command()),
                    MachineState::Offline { .. } => {
                        t(L("offline", "hors ligne", "sin conexión")).to_owned()
                    }
                }),
            )
            .child(span().class("machine__bar").attr("aria-hidden", "true"))
    });

    div()
        .class("lab")
        .attr_dyn("data-faulty", move || lab.with(Lab::faulty).to_string())
        .on_mount(move |_el| {
            #[cfg(target_arch = "wasm32")]
            crate::client::lab::start(_el, lab, logs);
        })
        .child(
            div()
                .class("sim__bar")
                .child(span().class("sim__led").attr("aria-hidden", "true"))
                .child(strong().text("runix lab"))
                .child(span().class("sim__branch").text_dyn(move || {
                    let size = lab.with(|l| l.size);
                    LAB_SIZES
                        .iter()
                        .find(|(_, machines)| *machines == size)
                        .map_or("custom", |(name, _)| name)
                        .to_lowercase()
                }))
                .child(span().class("sim__status").text_dyn(move || {
                    if lab.with(|l| l.latency > 0) {
                        t(L("network latency", "latence réseau", "latencia de red"))
                    } else if lab.with(Lab::faulty) {
                        t(L("machine lost", "machine perdue", "máquina perdida"))
                    } else {
                        t(L("healthy", "en bonne santé", "en buen estado"))
                    }
                    .to_owned()
                }))
                .child(
                    span()
                        .class("sim__time")
                        .text_dyn(move || seconds(lab.with(|l| l.clock))),
                ),
        )
        .child(
            div()
                .class("lab__sizes")
                .attr("role", "group")
                .attr(
                    "aria-label",
                    t(L(
                        "Size of the lab",
                        "Taille du laboratoire",
                        "Tamaño del laboratorio",
                    )),
                )
                .children(LAB_SIZES.map(|(name, size)| {
                    button()
                        .class("lab__size")
                        .attr("type", "button")
                        .attr_dyn("aria-pressed", move || {
                            lab.with(|l| l.size == size).to_string()
                        })
                        .on_click(move |_| lab_act(lab, logs, |l| l.scale(size)))
                        .child(strong().text(name))
                        .child(small().text(format!("{size}")))
                })),
        )
        .child(
            div()
                .class("lab__stats")
                .child(counter(t(L("queued", "en attente", "en cola")), "", |l| {
                    l.queue.len() as u32
                }))
                .child(counter(t(L("running", "en cours", "en curso")), "", |l| {
                    l.busy() as u32
                }))
                .child(counter(
                    t(L("done · real", "finis · réels", "hechos · reales")),
                    "lab__stat--real",
                    |l| l.done_real,
                ))
                .child(counter(
                    t(L(
                        "done · simulated",
                        "finis · simulés",
                        "hechos · simulados",
                    )),
                    "lab__stat--sim",
                    |l| l.done_simulated,
                ))
                .child(counter(
                    t(L("requeued", "remis en file", "reencolados")),
                    "lab__stat--err",
                    |l| l.requeued,
                )),
        )
        .child(div().class("lab__fleet").children(machines))
        .child(
            div()
                .class("sim__controls")
                .child(
                    button()
                        .class("btn btn--ghost btn--sm")
                        .attr("type", "button")
                        .on_click(move |_| lab_act(lab, logs, Lab::fault_offline))
                        .child(icon("bug"))
                        .child(span().text(t(L(
                            "Take a machine offline",
                            "Couper une machine",
                            "Desconectar una máquina",
                        )))),
                )
                .child(
                    button()
                        .class("btn btn--ghost btn--sm")
                        .attr("type", "button")
                        .on_click(move |_| lab_act(lab, logs, Lab::fault_latency))
                        .child(icon("observability"))
                        .child(span().text(t(L(
                            "Slow the network down",
                            "Ralentir le réseau",
                            "Ralentizar la red",
                        )))),
                )
                .child(
                    button()
                        .class("btn btn--warn btn--sm")
                        .attr("type", "button")
                        .bool_attr("hidden", move || !lab.with(Lab::faulty))
                        .on_click(move |_| lab_act(lab, logs, Lab::clear))
                        .child(icon("check"))
                        .child(span().text(t(L(
                            "Clear the faults",
                            "Effacer les pannes",
                            "Borrar los fallos",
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
                                .child(span().text("$ runix lab start --mode developer"))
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

// ----- The Apple pipeline: with and without a Mac ---------------------------------------

/// A step of the Apple pipeline.
pub struct AppleStep {
    /// What it is called while no Mac is connected, and once one is.
    pub name: &'static str,
    pub with_mac: &'static str,
    /// Without a Mac, the step can only be simulated; with one, it really runs there.
    pub needs_mac: bool,
    /// Duration, in ticks of 100 ms.
    pub ticks: u32,
}

const fn apple_step(name: &'static str, ticks: u32) -> AppleStep {
    AppleStep {
        name,
        with_mac: name,
        needs_mac: false,
        ticks,
    }
}

const fn apple_mac_step(name: &'static str, with_mac: &'static str, ticks: u32) -> AppleStep {
    AppleStep {
        name,
        with_mac,
        needs_mac: true,
        ticks,
    }
}

pub const APPLE_STEPS: [AppleStep; 10] = [
    apple_step("checkout", 5),
    apple_step("project inspection", 9),
    apple_step("dependency analysis", 8),
    apple_step("build settings validation", 8),
    apple_step("swift test · SwiftPM", 14),
    apple_mac_step("build simulation", "xcodebuild archive", 18),
    apple_mac_step("test simulation", "XCTest · iOS simulator", 16),
    apple_step("signing validation", 7),
    apple_mac_step("export simulation", "sign + export IPA", 10),
    apple_mac_step("release simulation", "App Store Connect upload", 10),
];

/// The Apple pipeline of the demo: the same workflow, with or without a remote Mac.
#[derive(Clone, PartialEq, Debug)]
pub struct ApplePipe {
    /// A remote Mac is connected.
    pub mac: bool,
    /// The step that runs (all done when it reaches the number of steps).
    pub step: usize,
    pub spent: u32,
    pub clock: u32,
    pub active: bool,
    pub started: bool,
}

impl Default for ApplePipe {
    fn default() -> Self {
        ApplePipe::new()
    }
}

impl ApplePipe {
    pub fn new() -> ApplePipe {
        ApplePipe {
            mac: false,
            step: 0,
            spent: 0,
            clock: 0,
            active: false,
            started: false,
        }
    }

    /// The step really runs (on Linux, or on the Mac when one is connected).
    pub fn real(&self, index: usize) -> bool {
        self.mac || !APPLE_STEPS[index].needs_mac
    }

    /// The machine a step runs on.
    pub fn machine(&self, index: usize) -> &'static str {
        match (APPLE_STEPS[index].needs_mac, self.mac) {
            (false, _) => "linux-01",
            (true, false) => "apple-sim",
            (true, true) => "remote-mac-01",
        }
    }

    pub fn name(&self, index: usize) -> &'static str {
        if self.mac {
            APPLE_STEPS[index].with_mac
        } else {
            APPLE_STEPS[index].name
        }
    }

    pub fn status(&self, index: usize) -> Status {
        if !self.started || index > self.step {
            Status::Pending
        } else if index == self.step {
            Status::Running
        } else {
            Status::Success
        }
    }

    pub fn done(&self) -> bool {
        self.started && self.step >= APPLE_STEPS.len()
    }

    /// Steps that really run, and steps that are simulated.
    pub fn counts(&self) -> (usize, usize) {
        let real = (0..APPLE_STEPS.len()).filter(|&i| self.real(i)).count();
        (real, APPLE_STEPS.len() - real)
    }

    pub fn start(&mut self) -> Vec<Log> {
        self.step = 0;
        self.spent = 0;
        self.clock = 0;
        self.active = true;
        self.started = true;
        vec![(
            0,
            "info",
            if self.mac {
                "$ runix pipeline run ios · remote-mac-01 connected".to_owned()
            } else {
                "$ runix pipeline run ios · no Mac connected".to_owned()
            },
        )]
    }

    /// Connects or disconnects the remote Mac, and runs the same workflow again.
    pub fn connect(&mut self, mac: bool) -> Vec<Log> {
        self.mac = mac;
        let mut logs = vec![(
            self.clock,
            if mac { "ok" } else { "info" },
            if mac {
                "remote-mac-01 registered · capabilities: xcode, ios, signing".to_owned()
            } else {
                "remote-mac-01 disconnected · Apple jobs go back to simulation".to_owned()
            },
        )];
        logs.extend(self.start());
        logs
    }

    /// One tick of 100 ms.
    pub fn step(&mut self) -> Vec<Log> {
        let mut logs = Vec::new();
        if !self.active || self.done() {
            return logs;
        }
        self.clock += 1;
        self.spent += 1;
        if self.spent < APPLE_STEPS[self.step].ticks {
            return logs;
        }
        let index = self.step;
        let real = self.real(index);
        logs.push((
            self.clock,
            if real { "ok" } else { "sim" },
            format!(
                "{} · {} · {}",
                self.name(index),
                self.machine(index),
                if real { "real" } else { "simulated" }
            ),
        ));
        self.step += 1;
        self.spent = 0;
        if self.done() {
            self.active = false;
            let (real, simulated) = self.counts();
            logs.push((
                self.clock,
                if simulated == 0 { "ok" } else { "info" },
                if simulated == 0 {
                    format!("result: real · {real} real steps · signed IPA uploaded")
                } else {
                    format!(
                        "result: hybrid · {real} real, {simulated} simulated · nothing to publish"
                    )
                },
            ));
        }
        logs
    }
}

/// Applies a change to the Apple pipeline and appends what it logged.
fn apple_act(
    pipe: State<ApplePipe>,
    logs: State<Vec<Log>>,
    f: impl FnOnce(&mut ApplePipe) -> Vec<Log>,
) {
    let mut new = Vec::new();
    pipe.update(|p| new = f(p));
    push_logs(logs, new);
    #[cfg(target_arch = "wasm32")]
    crate::client::apple::run(pipe, logs);
}

/// One iOS workflow, run without a Mac (what Linux can do is real, the rest simulated)
/// and with a remote Mac connected (everything real), without changing the workflow.
pub fn apple(props: &str) -> Node {
    let lang = lang(props);
    let pipe = use_state(ApplePipe::new());
    let logs = use_state(Vec::<Log>::new());
    let t = move |l: L| l.get(lang);
    let real = t(L("real", "réel", "real"));
    let simulated = t(L("simulated", "simulé", "simulado"));

    let steps = (0..APPLE_STEPS.len()).map(|index| {
        div()
            .class("job")
            .attr_dyn("data-status", move || {
                pipe.with(|p| p.status(index).key()).to_owned()
            })
            .attr_dyn("data-real", move || {
                pipe.with(|p| p.real(index)).to_string()
            })
            .style_dyn("--p", move || {
                let percent = pipe.with(|p| match p.status(index) {
                    Status::Success => 100,
                    Status::Running => p.spent * 100 / APPLE_STEPS[index].ticks,
                    _ => 0,
                });
                format!("{percent}%")
            })
            .child(span().class("job__state").attr("aria-hidden", "true"))
            .child(
                span()
                    .class("job__text")
                    .child(strong().text_dyn(move || pipe.with(|p| p.name(index)).to_owned()))
                    .child(small().text_dyn(move || {
                        let (machine, is_real) = pipe.with(|p| (p.machine(index), p.real(index)));
                        format!("{machine} · {}", if is_real { real } else { simulated })
                    })),
            )
            .child(span().class("job__bar").attr("aria-hidden", "true"))
    });

    div()
        .class("sim apipe")
        .attr_dyn("data-mac", move || pipe.with(|p| p.mac).to_string())
        .attr_dyn("data-state", move || {
            pipe.with(|p| {
                if p.done() {
                    "success"
                } else if p.active {
                    "running"
                } else {
                    "idle"
                }
            })
            .to_owned()
        })
        .on_mount(move |_el| {
            #[cfg(target_arch = "wasm32")]
            crate::client::apple::autostart(_el, pipe, logs);
        })
        .child(
            div()
                .class("sim__bar")
                .child(span().class("sim__led").attr("aria-hidden", "true"))
                .child(strong().text("ios · release"))
                .child(span().class("sim__branch").text_dyn(move || {
                    if pipe.with(|p| p.mac) {
                        "remote-mac-01"
                    } else {
                        "no mac"
                    }
                    .to_owned()
                }))
                .child(
                    span()
                        .class("sim__time")
                        .text_dyn(move || seconds(pipe.with(|p| p.clock))),
                ),
        )
        .child(div().class("apipe__steps").children(steps))
        .child(
            p().class("apipe__verdict")
                .attr_dyn("data-result", move || {
                    pipe.with(|p| match (p.done(), p.mac) {
                        (false, _) => "pending",
                        (true, true) => "real",
                        (true, false) => "hybrid",
                    })
                    .to_owned()
                })
                .text_dyn(move || {
                    let (done, (real_steps, simulated_steps)) =
                        pipe.with(|p| (p.done(), p.counts()));
                    if !done {
                        return t(L(
                            "Same workflow, two ways to run it.",
                            "Le même workflow, deux façons de l'exécuter.",
                            "El mismo workflow, dos formas de ejecutarlo.",
                        ))
                        .to_owned();
                    }
                    if simulated_steps == 0 {
                        t(L(
                            "REAL · every step really ran: the app is built, signed and sent.",
                            "RÉEL · chaque étape a réellement tourné : l'app est compilée, signée et envoyée.",
                            "REAL · cada paso se ejecutó de verdad: la app está compilada, firmada y enviada.",
                        ))
                        .to_owned()
                    } else {
                        t(L(
                            "HYBRID · {r} real steps, {s} simulated: validated, but nothing to publish.",
                            "HYBRIDE · {r} étapes réelles, {s} simulées : validé, mais rien à publier.",
                            "HÍBRIDO · {r} pasos reales, {s} simulados: validado, pero nada que publicar.",
                        ))
                        .replace("{r}", &real_steps.to_string())
                        .replace("{s}", &simulated_steps.to_string())
                    }
                }),
        )
        .child(
            div()
                .class("sim__controls")
                .child(
                    button()
                        .class("btn btn--ghost btn--sm btn--mac")
                        .attr("type", "button")
                        .attr_dyn("aria-pressed", move || pipe.with(|p| p.mac).to_string())
                        .on_click(move |_| {
                            apple_act(pipe, logs, |p| {
                                let mac = !p.mac;
                                p.connect(mac)
                            });
                        })
                        .child(icon("runner"))
                        .child(span().text_dyn(move || {
                            if pipe.with(|p| p.mac) {
                                t(L(
                                    "Disconnect the remote Mac",
                                    "Débrancher le Mac distant",
                                    "Desconectar el Mac remoto",
                                ))
                            } else {
                                t(L(
                                    "Connect a remote Mac",
                                    "Brancher un Mac distant",
                                    "Conectar un Mac remoto",
                                ))
                            }
                            .to_owned()
                        })),
                )
                .child(
                    button()
                        .class("btn btn--primary btn--sm")
                        .attr("type", "button")
                        .bool_attr("disabled", move || pipe.with(|p| p.active))
                        .on_click(move |_| apple_act(pipe, logs, ApplePipe::start))
                        .child(icon("play"))
                        .child(span().text(t(L("Run again", "Relancer", "Ejecutar de nuevo")))),
                ),
        )
        .child(
            div()
                .class("sim__logs")
                .attr("role", "log")
                .attr("aria-label", t(L("Live logs", "Logs en direct", "Logs en directo")))
                .children_dyn(move || {
                    let lines = logs.with(|l| {
                        l.iter()
                            .rev()
                            .take(7)
                            .rev()
                            .cloned()
                            .collect::<Vec<Log>>()
                    });
                    if lines.is_empty() {
                        return vec![
                            p().attr("data-kind", "info")
                                .child(span().text("0.0s"))
                                .child(span().text("$ runix pipeline run ios"))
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

    #[test]
    fn the_lab_only_places_jobs_on_compatible_machines() {
        let mut lab = Lab::new();
        lab.scale(16);
        for _ in 0..600 {
            lab.step();
            for (index, machine) in lab.machines.iter().enumerate() {
                if let MachineState::Busy { job, .. } = machine {
                    assert!(index < lab.size);
                    assert!(LAB_MACHINES[index].0.runs(job.target), "{job:?} on {index}");
                }
            }
        }
        // Real and simulated results are counted apart, and both happen.
        assert!(lab.done_real > 10, "{}", lab.done_real);
        assert!(lab.done_simulated > 10, "{}", lab.done_simulated);
        assert_eq!(lab.requeued, 0);
    }

    #[test]
    fn a_lost_machine_gives_its_job_back_then_returns() {
        let mut lab = Lab::new();
        for _ in 0..40 {
            lab.step();
        }
        assert!(lab.busy() > 0);
        let logs = lab.fault_offline();
        assert_eq!(logs.len(), 2);
        assert_eq!(lab.requeued, 1);
        assert!(lab.faulty());
        let offline = lab
            .machines
            .iter()
            .position(|m| matches!(m, MachineState::Offline { .. }))
            .unwrap();
        for _ in 0..59 {
            lab.step();
            assert!(matches!(
                lab.machines[offline],
                MachineState::Offline { .. }
            ));
        }
        lab.step();
        assert!(!lab.faulty());
        lab.fault_offline();
        lab.fault_latency();
        lab.clear();
        assert!(!lab.faulty());
    }

    #[test]
    fn latency_slows_jobs_down_and_scaling_keeps_them() {
        let finished = |latency: bool| {
            let mut lab = Lab::new();
            for _ in 0..200 {
                if latency && lab.latency == 0 {
                    lab.fault_latency();
                }
                lab.step();
            }
            lab.done_real + lab.done_simulated
        };
        assert!(finished(true) < finished(false));

        let mut lab = Lab::new();
        lab.scale(16);
        for _ in 0..60 {
            lab.step();
        }
        let before = lab.busy() + lab.queue.len();
        lab.scale(2);
        assert_eq!(lab.size, 2);
        assert!(lab.busy() <= 2);
        // Only what a Linux and a Mac machine can run stays in the queue.
        assert!(lab.queue.iter().all(|j| j.target != Fleet::Arm));
        assert!(lab.busy() + lab.queue.len() <= before);
        assert_eq!(machine_name(0), "linux-01");
        assert_eq!(machine_name(15), "macintel-02");
    }

    #[test]
    fn without_a_mac_the_apple_steps_are_simulated_and_said_so() {
        let mut pipe = ApplePipe::new();
        let mut logs = pipe.start();
        for _ in 0..500 {
            logs.extend(pipe.step());
        }
        assert!(pipe.done());
        assert_eq!(pipe.counts(), (6, 4));
        // What Linux can run is real, SwiftPM tests included.
        assert!(pipe.real(4));
        assert_eq!(pipe.machine(4), "linux-01");
        assert!(!pipe.real(5));
        assert_eq!(pipe.machine(5), "apple-sim");
        assert_eq!(logs.iter().filter(|l| l.1 == "sim").count(), 4);
        let last = &logs.last().unwrap().2;
        assert!(
            last.contains("hybrid") && last.contains("nothing to publish"),
            "{last}"
        );
    }

    #[test]
    fn a_remote_mac_makes_the_same_workflow_real() {
        let mut pipe = ApplePipe::new();
        let mut logs = pipe.connect(true);
        assert!(pipe.active && pipe.mac);
        for _ in 0..500 {
            logs.extend(pipe.step());
        }
        assert!(pipe.done());
        assert_eq!(pipe.counts(), (10, 0));
        assert_eq!(pipe.name(5), "xcodebuild archive");
        assert_eq!(pipe.machine(5), "remote-mac-01");
        // The steps Linux runs stay on Linux.
        assert_eq!(pipe.machine(1), "linux-01");
        assert!(logs.iter().all(|l| l.1 != "sim"));
        assert!(logs.last().unwrap().2.contains("result: real"));
        // The same number of steps, with or without the Mac.
        assert!(
            APPLE_STEPS
                .iter()
                .all(|s| !s.name.is_empty() && !s.with_mac.is_empty())
        );
    }
}
